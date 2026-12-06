use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use yichen_file_native::NativeError;

const RANGE_BYTES: usize = 1_048_576;
const PAGE_ITEMS: usize = 128;
const SCAN_ITEMS: usize = 20_000;

#[cfg(test)]
std::thread_local! {
    static OMIT_BIRTH_OBSERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn without_birth_observation<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            OMIT_BIRTH_OBSERVATION.with(|mask| mask.set(self.0));
        }
    }
    let _restore = Restore(OMIT_BIRTH_OBSERVATION.with(|mask| mask.replace(true)));
    run()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UnixTime {
    pub seconds: i64,
    pub nanoseconds: u32,
}

impl UnixTime {
    fn new(seconds: i64, nanoseconds: i64) -> Result<Self, NativeError> {
        if !(0..1_000_000_000).contains(&nanoseconds) {
            return Err(NativeError::UnsafeObject);
        }
        Ok(Self {
            seconds,
            nanoseconds: nanoseconds as u32,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IdentityProfile {
    UnixDeviceInode,
}

/// A live fd prevents inode reuse. A cold locator requires real birth evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entity {
    profile: IdentityProfile,
    pub device: u64,
    pub inode: u64,
    pub birth: Option<UnixTime>,
}

impl Entity {
    #[cfg(test)]
    pub(crate) fn fixture(device: u64, inode: u64) -> Self {
        Self {
            profile: IdentityProfile::UnixDeviceInode,
            device,
            inode,
            birth: Some(UnixTime {
                seconds: 1,
                nanoseconds: 0,
            }),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), NativeError> {
        if self.inode == 0
            || self
                .birth
                .is_some_and(|time| time.nanoseconds >= 1_000_000_000)
        {
            return Err(NativeError::UnsafeObject);
        }
        Ok(())
    }
    pub(crate) fn same_volume(&self, other: &Self) -> bool {
        self.device == other.device
    }
    pub(crate) fn require_cold_reopen(&self) -> Result<(), NativeError> {
        self.validate()?;
        if self.birth.is_none() {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        Ok(())
    }
    fn same_fd_entity(&self, other: &Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.birth.is_none_or(|birth| other.birth == Some(birth))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ObjectSnapshot {
    pub identity: Entity,
    pub directory: bool,
    pub length: u64,
    pub last_write_time: UnixTime,
    pub change_time: UnixTime,
    pub attributes: u32,
    pub owner: u32,
    pub group: u32,
    pub links: u64,
}

pub(super) struct Domain {
    _lock: OwnedFd,
    closed: AtomicBool,
    active: AtomicUsize,
}

impl Domain {
    pub(super) fn new(lock: OwnedFd) -> Arc<Self> {
        Arc::new(Self {
            _lock: lock,
            closed: AtomicBool::new(false),
            active: AtomicUsize::new(0),
        })
    }
    fn begin(self: &Arc<Self>) -> Result<IoPermit, NativeError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(NativeError::Unavailable);
        }
        self.active.fetch_add(1, Ordering::AcqRel);
        if self.closed.load(Ordering::Acquire) {
            self.active.fetch_sub(1, Ordering::AcqRel);
            return Err(NativeError::Unavailable);
        }
        Ok(IoPermit(self.clone()))
    }
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
    pub(super) fn idle(&self) -> bool {
        self.active.load(Ordering::Acquire) == 0
    }
    pub(super) fn available(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
    }
}

struct IoPermit(Arc<Domain>);
impl Drop for IoPermit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Held {
    fd: OwnedFd,
    domain: Arc<Domain>,
    identity: Entity,
    directory: bool,
    private: bool,
}

impl Held {
    fn new(
        fd: OwnedFd,
        domain: Arc<Domain>,
        directory: bool,
        private: bool,
    ) -> Result<Arc<Self>, NativeError> {
        let snapshot = snapshot_fd(&fd)?;
        if snapshot.directory != directory {
            return Err(NativeError::UnsafeObject);
        }
        if private {
            private_snapshot(snapshot)?;
        }
        Ok(Arc::new(Self {
            fd,
            domain,
            identity: snapshot.identity,
            directory,
            private,
        }))
    }
    fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        let snapshot = snapshot_fd(&self.fd)?;
        if !self.identity.same_fd_entity(&snapshot.identity) || snapshot.directory != self.directory
        {
            return Err(NativeError::VersionConflict);
        }
        if self.private {
            private_snapshot(snapshot)?;
        }
        Ok(snapshot)
    }
}

#[derive(Clone)]
pub(crate) struct RemoteDirectory {
    held: Arc<Held>,
}
pub(crate) struct RemotePrivateDirectory {
    directory: RemoteDirectory,
}
pub(crate) struct RemoteFile {
    held: Arc<Held>,
    writable: bool,
    link: Mutex<Option<Link>>,
}
pub(crate) struct RemoteOwnedStaging {
    file: RemoteFile,
}
struct Link {
    parent: RemoteDirectory,
    name: OsString,
}

impl RemoteDirectory {
    /// The only pathname entry is a trusted native user choice/startup root.
    pub(super) fn selected(path: &Path, domain: Arc<Domain>) -> Result<Self, NativeError> {
        if !path.is_absolute() {
            return Err(NativeError::InvalidName);
        }
        let _io = domain.begin()?;
        let fd = fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        Self::from_fd(fd, domain, false)
    }
    pub(super) fn from_fd(
        fd: OwnedFd,
        domain: Arc<Domain>,
        private: bool,
    ) -> Result<Self, NativeError> {
        Ok(Self {
            held: Held::new(fd, domain, true, private)?,
        })
    }
    pub(super) fn domain(&self) -> &Arc<Domain> {
        &self.held.domain
    }
    pub(super) fn fd(&self) -> &OwnedFd {
        &self.held.fd
    }
    pub(crate) fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        let _io = self.held.domain.begin()?;
        self.held.snapshot()
    }
    pub(crate) fn open_directory(&self, name: &OsStr) -> Result<Self, NativeError> {
        one_name(name)?;
        let _io = self.held.domain.begin()?;
        self.held.snapshot()?;
        let fd = fs::openat(
            &self.held.fd,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        Self::from_fd(fd, self.held.domain.clone(), false)
    }
    pub(crate) fn open_file(&self, name: &OsStr, movable: bool) -> Result<RemoteFile, NativeError> {
        one_name(name)?;
        let _io = self.held.domain.begin()?;
        self.held.snapshot()?;
        let access = if movable {
            OFlags::RDWR
        } else {
            OFlags::RDONLY
        };
        let fd = fs::openat(
            &self.held.fd,
            name,
            access | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        RemoteFile::from_fd(
            fd,
            self.held.domain.clone(),
            movable,
            false,
            Some(Link {
                parent: self.clone(),
                name: name.to_owned(),
            }),
        )
    }
    pub(crate) fn list_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<OsString>, bool), NativeError> {
        if limit == 0 || limit > PAGE_ITEMS || skip > SCAN_ITEMS {
            return Err(NativeError::LimitExceeded);
        }
        let _io = self.held.domain.begin()?;
        let before = self.held.snapshot()?;
        let mut directory = fs::Dir::read_from(&self.held.fd).map_err(map_errno)?;
        let mut names = Vec::with_capacity(limit);
        let mut visited = 0usize;
        let mut more = false;
        for entry in &mut directory {
            let entry = entry.map_err(map_errno)?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            if visited >= skip {
                if names.len() == limit {
                    more = true;
                    break;
                }
                names.push(OsString::from_vec(bytes.to_vec()));
            }
            visited += 1;
        }
        if self.held.snapshot()? != before {
            return Err(NativeError::VersionConflict);
        }
        Ok((names, more))
    }
    pub(crate) fn metadata_batch(
        &self,
        names: &[OsString],
    ) -> Result<Vec<Result<ObjectSnapshot, NativeError>>, NativeError> {
        if names.len() > PAGE_ITEMS {
            return Err(NativeError::LimitExceeded);
        }
        let _io = self.held.domain.begin()?;
        let before = self.held.snapshot()?;
        let result = names
            .iter()
            .map(|name| {
                one_name(name)?;
                let metadata = fs::statat(&self.held.fd, name, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(map_errno)?;
                match FileType::from_raw_mode(metadata.st_mode) {
                    FileType::Directory => self.open_directory(name)?.snapshot(),
                    FileType::RegularFile => self.open_file(name, false)?.snapshot(),
                    _ => Err(NativeError::UnsafeObject),
                }
            })
            .collect();
        if self.held.snapshot()? != before {
            return Err(NativeError::VersionConflict);
        }
        Ok(result)
    }
    pub(crate) fn create_private_directory(
        &self,
        name: &str,
    ) -> Result<RemotePrivateDirectory, NativeError> {
        one_name(OsStr::new(name))?;
        let _io = self.held.domain.begin()?;
        self.held.snapshot()?;
        fs::mkdirat(&self.held.fd, name, Mode::RWXU).map_err(map_errno)?;
        // Creation has happened. Any later failure keeps the owned namespace.
        let opened = self
            .open_directory(OsStr::new(name))
            .map_err(|_| NativeError::EffectUncertain)?;
        private_snapshot(
            opened
                .snapshot()
                .map_err(|_| NativeError::EffectUncertain)?,
        )
        .map_err(|_| NativeError::EffectUncertain)?;
        fs::fsync(&self.held.fd).map_err(|_| NativeError::EffectUncertain)?;
        Ok(RemotePrivateDirectory { directory: opened })
    }
    pub(crate) fn open_private_directory(
        &self,
        name: &OsStr,
        expected: Entity,
    ) -> Result<RemotePrivateDirectory, NativeError> {
        expected.validate()?;
        let opened = self.open_directory(name)?;
        let snapshot = opened.snapshot()?;
        private_snapshot(snapshot)?;
        if snapshot.identity != expected {
            return Err(NativeError::VersionConflict);
        }
        Ok(RemotePrivateDirectory { directory: opened })
    }
}

impl RemotePrivateDirectory {
    pub(crate) fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        let snapshot = self.directory.snapshot()?;
        private_snapshot(snapshot)?;
        Ok(snapshot)
    }
    pub(crate) fn create_staging(&self, name: &str) -> Result<RemoteFile, NativeError> {
        one_name(OsStr::new(name))?;
        let _io = self.directory.held.domain.begin()?;
        self.snapshot()?;
        let fd = fs::openat(
            self.directory.fd(),
            name,
            OFlags::RDWR
                | OFlags::CREATE
                | OFlags::EXCL
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC
                | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(map_errno)?;
        let file = RemoteFile::from_fd(
            fd,
            self.directory.held.domain.clone(),
            true,
            true,
            Some(Link {
                parent: self.directory.clone(),
                name: name.into(),
            }),
        )
        .map_err(|_| NativeError::EffectUncertain)?;
        fs::fsync(self.directory.fd()).map_err(|_| NativeError::EffectUncertain)?;
        Ok(file)
    }
    pub(crate) fn open_staging(&self, name: &OsStr) -> Result<RemoteFile, NativeError> {
        self.snapshot()?;
        let mut file = self.directory.open_file(name, true)?;
        private_snapshot(file.snapshot()?)?;
        // A private file stays owner-only even after its parent cap is released.
        if let Some(held) = Arc::get_mut(&mut file.held) {
            held.private = true;
        }
        Ok(file)
    }
    pub(crate) fn open_owned_staging(
        &self,
        name: &OsStr,
        expected: Entity,
        max_bytes: u64,
    ) -> Result<RemoteOwnedStaging, NativeError> {
        expected.require_cold_reopen()?;
        let file = self.open_staging(name)?;
        let snapshot = file.snapshot()?;
        if snapshot.identity != expected || snapshot.length > max_bytes {
            return Err(NativeError::VersionConflict);
        }
        Ok(RemoteOwnedStaging { file })
    }

    pub(crate) fn consume_live_owned_staging(
        &self,
        name: &OsStr,
        file: RemoteFile,
        expected: ObjectSnapshot,
        max_bytes: u64,
    ) -> Result<RemoteOwnedStaging, NativeError> {
        one_name(name)?;
        if !file.writable
            || !file.held.private
            || !Arc::ptr_eq(&file.held.domain, self.directory.domain())
        {
            return Err(NativeError::AccessDenied);
        }
        let _io = self.directory.held.domain.begin()?;
        let parent = self.snapshot()?;
        qualify_live_owned(file.snapshot()?, expected, max_bytes)?;
        {
            let link = file.link.lock().map_err(|_| NativeError::Unavailable)?;
            let link = link.as_ref().ok_or(NativeError::AccessDenied)?;
            if link.name.as_os_str() != name
                || !Arc::ptr_eq(link.parent.domain(), self.directory.domain())
            {
                return Err(NativeError::AccessDenied);
            }
            let origin = link.parent.snapshot()?;
            private_snapshot(origin)?;
            if origin.identity != parent.identity {
                return Err(NativeError::VersionConflict);
            }
            // Inspect the name without opening another file capability.
            let named =
                fs::statat(self.directory.fd(), name, AtFlags::SYMLINK_NOFOLLOW).map_err(map_errno)?;
            if !named_stat_matches(&named, expected)? {
                return Err(NativeError::VersionConflict);
            }
            if self.snapshot()?.identity != parent.identity
                || link.parent.snapshot()?.identity != parent.identity {
                return Err(NativeError::VersionConflict);
            }
            qualify_live_owned(file.snapshot()?, expected, max_bytes)?;
        }
        // Failure consumes/drops the old File too; no reopen or reusable fallback.
        Ok(RemoteOwnedStaging { file })
    }
}

impl RemoteFile {
    #[cfg(test)]
    pub(super) fn fixture_raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.held.fd.as_raw_fd()
    }

    fn from_fd(
        fd: OwnedFd,
        domain: Arc<Domain>,
        writable: bool,
        private: bool,
        link: Option<Link>,
    ) -> Result<Self, NativeError> {
        Ok(Self {
            held: Held::new(fd, domain, false, private)?,
            writable,
            link: Mutex::new(link),
        })
    }
    pub(super) fn selected(path: &Path, domain: Arc<Domain>) -> Result<Self, NativeError> {
        if !path.is_absolute() {
            return Err(NativeError::InvalidName);
        }
        let _io = domain.begin()?;
        let fd = fs::open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        Self::from_fd(fd, domain, false, false, None)
    }
    pub(crate) fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        let _io = self.held.domain.begin()?;
        self.held.snapshot()
    }
    pub(crate) fn read_range(
        &mut self,
        expected: ObjectSnapshot,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, NativeError> {
        if length as usize > RANGE_BYTES
            || offset > expected.length
            || u64::from(length) > expected.length - offset
        {
            return Err(NativeError::LimitExceeded);
        }
        let _io = self.held.domain.begin()?;
        if self.held.snapshot()? != expected {
            return Err(NativeError::VersionConflict);
        }
        let mut bytes = vec![0; length as usize];
        let mut read = 0;
        while read < bytes.len() {
            match rustix::io::pread(&self.held.fd, &mut bytes[read..], offset + read as u64) {
                Ok(0) => return Err(NativeError::VersionConflict),
                Ok(count) => read += count,
                Err(Errno::INTR) => {}
                Err(error) => return Err(map_errno(error)),
            }
        }
        if self.held.snapshot()? != expected {
            return Err(NativeError::VersionConflict);
        }
        Ok(bytes)
    }
    pub(crate) fn write_range(&mut self, offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        if !self.writable {
            return Err(NativeError::AccessDenied);
        }
        if bytes.is_empty()
            || bytes.len() > RANGE_BYTES
            || offset
                .checked_add(bytes.len() as u64)
                .is_none_or(|end| end > i64::MAX as u64)
        {
            return Err(NativeError::LimitExceeded);
        }
        let _io = self.held.domain.begin()?;
        self.held.snapshot()?;
        let mut written = 0;
        while written < bytes.len() {
            match rustix::io::pwrite(&self.held.fd, &bytes[written..], offset + written as u64) {
                Ok(0) => return Err(NativeError::EffectUncertain),
                Ok(count) => written += count,
                Err(Errno::INTR) => {}
                Err(_) => return Err(NativeError::EffectUncertain),
            }
        }
        fs::fsync(&self.held.fd).map_err(|_| NativeError::EffectUncertain)?;
        self.held
            .snapshot()
            .map_err(|_| NativeError::EffectUncertain)?;
        Ok(())
    }
    pub(crate) fn sync(&self) -> Result<(), NativeError> {
        let _io = self.held.domain.begin()?;
        self.held.snapshot()?;
        fs::fsync(&self.held.fd).map_err(|_| NativeError::EffectUncertain)
    }
    pub(crate) fn rename_to(
        &self,
        parent: &RemoteDirectory,
        name: &str,
    ) -> Result<ObjectSnapshot, NativeError> {
        if !self.writable || !Arc::ptr_eq(&self.held.domain, parent.domain()) {
            return Err(NativeError::AccessDenied);
        }
        one_name(OsStr::new(name))?;
        let _io = self.held.domain.begin()?;
        let before = self.held.snapshot()?;
        parent.snapshot()?;
        let mut link = self.link.lock().map_err(|_| NativeError::Unavailable)?;
        let source = link.as_ref().ok_or(NativeError::AccessDenied)?;
        source.parent.snapshot()?;
        if named_entity(source.parent.fd(), &source.name)? != before.identity {
            return Err(NativeError::VersionConflict);
        }
        fs::renameat_with(
            source.parent.fd(),
            &source.name,
            parent.fd(),
            name,
            RenameFlags::NOREPLACE,
        )
        .map_err(map_errno)?;
        // Never replay after an issued move with unknown durability/entity.
        let old_parent = source.parent.clone();
        *link = Some(Link {
            parent: parent.clone(),
            name: name.into(),
        });
        if named_entity(parent.fd(), OsStr::new(name)).map_err(|_| NativeError::EffectUncertain)?
            != before.identity
        {
            return Err(NativeError::EffectUncertain);
        }
        fs::fsync(old_parent.fd()).map_err(|_| NativeError::EffectUncertain)?;
        fs::fsync(parent.fd()).map_err(|_| NativeError::EffectUncertain)?;
        self.held
            .snapshot()
            .map_err(|_| NativeError::EffectUncertain)
    }
}

impl RemoteOwnedStaging {
    #[cfg(test)]
    pub(super) fn fixture_raw_fd(&self) -> std::os::fd::RawFd {
        self.file.fixture_raw_fd()
    }

    pub(crate) fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        self.file.snapshot()
    }
    pub(crate) fn remove_owned(&mut self) -> Result<(), NativeError> {
        let _io = self.file.held.domain.begin()?;
        let before = self.file.held.snapshot()?;
        let mut link = self
            .file
            .link
            .lock()
            .map_err(|_| NativeError::Unavailable)?;
        let current = link.as_ref().ok_or(NativeError::Conflict)?;
        private_snapshot(current.parent.snapshot()?)?;
        if before.links != 1 || named_entity(current.parent.fd(), &current.name)? != before.identity
        {
            return Err(NativeError::VersionConflict);
        }
        fs::unlinkat(current.parent.fd(), &current.name, AtFlags::empty()).map_err(map_errno)?;
        fs::fsync(current.parent.fd()).map_err(|_| NativeError::EffectUncertain)?;
        let metadata = fs::fstat(&self.file.held.fd).map_err(|_| NativeError::EffectUncertain)?;
        if metadata.st_nlink != 0 {
            return Err(NativeError::EffectUncertain);
        }
        *link = None;
        Ok(())
    }
}

pub(super) fn one_name(name: &OsStr) -> Result<(), NativeError> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 255
        || bytes.contains(&0)
        || bytes.contains(&b'/')
        || matches!(bytes, b"." | b"..")
    {
        return Err(NativeError::InvalidName);
    }
    Ok(())
}

pub(super) fn private_snapshot(snapshot: ObjectSnapshot) -> Result<(), NativeError> {
    let required = if snapshot.directory { 0o700 } else { 0o600 };
    if snapshot.owner != rustix::process::geteuid().as_raw()
        || snapshot.attributes & 0o077 != 0
        || snapshot.attributes & required != required
        || (!snapshot.directory && snapshot.links != 1)
    {
        return Err(NativeError::AccessDenied);
    }
    Ok(())
}

fn qualify_live_owned(
    actual: ObjectSnapshot,
    expected: ObjectSnapshot,
    max_bytes: u64,
) -> Result<(), NativeError> {
    if actual.directory || expected.directory {
        return Err(NativeError::UnsafeObject);
    }
    if actual.length > max_bytes || expected.length > max_bytes {
        return Err(NativeError::LimitExceeded);
    }
    private_snapshot(actual)?;
    if actual != expected {
        return Err(NativeError::VersionConflict);
    }
    Ok(())
}

fn named_stat_matches(stat: &fs::Stat, expected: ObjectSnapshot) -> Result<bool, NativeError> {
    Ok(FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_size >= 0
        && stat.st_dev as u64 == expected.identity.device
        && stat.st_ino as u64 == expected.identity.inode
        && stat.st_size as u64 == expected.length
        && stat.st_mode as u32 == expected.attributes
        && stat.st_uid == expected.owner
        && stat.st_gid == expected.group
        && stat.st_nlink as u64 == expected.links
        && UnixTime::new(stat.st_mtime as i64, stat.st_mtime_nsec as i64)? == expected.last_write_time
        && UnixTime::new(stat.st_ctime as i64, stat.st_ctime_nsec as i64)? == expected.change_time)
}

pub(super) fn snapshot_fd(fd: impl AsFd) -> Result<ObjectSnapshot, NativeError> {
    let stat = fs::fstat(&fd).map_err(map_errno)?;
    let directory = match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => true,
        FileType::RegularFile => false,
        _ => return Err(NativeError::UnsafeObject),
    };
    if stat.st_nlink == 0 || stat.st_size < 0 {
        return Err(NativeError::UnsafeObject);
    }
    let birth = birth_fd(&fd, &stat)?;
    #[cfg(test)]
    let birth = OMIT_BIRTH_OBSERVATION.with(|mask| if mask.get() { None } else { birth });
    let identity = Entity {
        profile: IdentityProfile::UnixDeviceInode,
        device: stat.st_dev as u64,
        inode: stat.st_ino as u64,
        birth,
    };
    identity.validate()?;
    Ok(ObjectSnapshot {
        identity,
        directory,
        length: stat.st_size as u64,
        last_write_time: UnixTime::new(stat.st_mtime as i64, stat.st_mtime_nsec as i64)?,
        change_time: UnixTime::new(stat.st_ctime as i64, stat.st_ctime_nsec as i64)?,
        attributes: stat.st_mode as u32,
        owner: stat.st_uid,
        group: stat.st_gid,
        links: stat.st_nlink as u64,
    })
}

#[cfg(target_os = "linux")]
fn birth_fd(fd: impl AsFd, stat: &fs::Stat) -> Result<Option<UnixTime>, NativeError> {
    let value = match fs::statx(
        fd,
        "",
        AtFlags::EMPTY_PATH,
        fs::StatxFlags::BASIC_STATS | fs::StatxFlags::BTIME,
    ) {
        Ok(value) => value,
        Err(Errno::NOSYS | Errno::OPNOTSUPP | Errno::INVAL | Errno::PERM) => return Ok(None),
        Err(error) => return Err(map_errno(error)),
    };
    let has = |flag: fs::StatxFlags| value.stx_mask & flag.bits() != 0;
    if (has(fs::StatxFlags::INO) && value.stx_ino != stat.st_ino as u64)
        || (has(fs::StatxFlags::SIZE) && value.stx_size != stat.st_size as u64)
        || (has(fs::StatxFlags::TYPE)
            && FileType::from_raw_mode(u32::from(value.stx_mode))
                != FileType::from_raw_mode(stat.st_mode))
        || (has(fs::StatxFlags::MODE)
            && u32::from(value.stx_mode) & 0o7777 != stat.st_mode as u32 & 0o7777)
        || (has(fs::StatxFlags::UID) && value.stx_uid != stat.st_uid)
        || (has(fs::StatxFlags::GID) && value.stx_gid != stat.st_gid)
        || (has(fs::StatxFlags::NLINK) && value.stx_nlink as u64 != stat.st_nlink as u64)
        || (has(fs::StatxFlags::MTIME)
            && (value.stx_mtime.tv_sec != stat.st_mtime as i64
                || value.stx_mtime.tv_nsec as u64 != stat.st_mtime_nsec as u64))
        || (has(fs::StatxFlags::CTIME)
            && (value.stx_ctime.tv_sec != stat.st_ctime as i64
                || value.stx_ctime.tv_nsec as u64 != stat.st_ctime_nsec as u64))
    {
        return Err(NativeError::VersionConflict);
    }
    if value.stx_mask & fs::StatxFlags::BTIME.bits() == 0 {
        return Ok(None);
    }
    let birth = UnixTime::new(value.stx_btime.tv_sec, i64::from(value.stx_btime.tv_nsec))?;
    Ok((birth.seconds != 0 || birth.nanoseconds != 0).then_some(birth))
}

#[cfg(target_os = "macos")]
fn birth_fd(_fd: impl AsFd, stat: &fs::Stat) -> Result<Option<UnixTime>, NativeError> {
    let birth = UnixTime::new(stat.st_birthtime as i64, stat.st_birthtime_nsec as i64)?;
    Ok((birth.seconds != 0 || birth.nanoseconds != 0).then_some(birth))
}

fn named_entity(parent: impl AsFd, name: &OsStr) -> Result<Entity, NativeError> {
    one_name(name)?;
    let fd = fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(map_errno)?;
    Ok(snapshot_fd(&fd)?.identity)
}

pub(super) fn map_errno(error: Errno) -> NativeError {
    match error {
        Errno::NOENT => NativeError::NotFound,
        Errno::EXIST => NativeError::Conflict,
        Errno::ACCES | Errno::PERM => NativeError::AccessDenied,
        Errno::LOOP | Errno::NOTDIR => NativeError::UnsafeObject,
        Errno::NAMETOOLONG | Errno::INVAL => NativeError::InvalidName,
        _ => NativeError::Unavailable,
    }
}
