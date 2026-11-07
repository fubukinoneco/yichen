use super::*;
use yichen_file_native::{NativePurgeCursor, NativePurgeEntry, NativePurgePage, NativePurgeRemoval};

pub(crate) enum PurgeCursor {
    InProcess(NativePurgeCursor),
    Worker(yichen_file_worker::RemotePurgeCursor),
}

impl PurgeCursor {
    pub fn root_snapshot(&self) -> ObjectSnapshot {
        match self { Self::InProcess(value) => value.root_snapshot(), Self::Worker(value) => value.root_snapshot() }
    }
    pub fn directory_snapshot(&self) -> ObjectSnapshot {
        match self { Self::InProcess(value) => value.directory_snapshot(), Self::Worker(value) => value.directory_snapshot() }
    }
    pub fn next_page(&self, limit: usize) -> Result<NativePurgePage, NativeError> {
        match self { Self::InProcess(value) => value.next_page(limit), Self::Worker(value) => value.next_page(limit) }
    }
}

impl PrivateDirectory {
    pub fn recycle_purge_snapshot(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<ObjectSnapshot, NativeError> {
        match self { Self::InProcess(value) => value.recycle_purge_snapshot(name, expected),
            Self::Worker(value) => value.recycle_purge_snapshot(name, expected) }
    }
    pub fn open_recycle_purge_cursor(&self, name: &OsStr, expected: ObjectSnapshot,
        relative: &[NativePurgeEntry]) -> Result<PurgeCursor, NativeError> {
        match self { Self::InProcess(value) => Ok(PurgeCursor::InProcess(value.open_recycle_purge_cursor(name, expected, relative)?)),
            Self::Worker(value) => Ok(PurgeCursor::Worker(value.open_recycle_purge_cursor(name, expected, relative)?)) }
    }
    pub fn purge_recycle_entry(&self, name: &OsStr, expected: ObjectSnapshot,
        relative: &[NativePurgeEntry]) -> Result<NativePurgeRemoval, NativeError> {
        match self { Self::InProcess(value) => value.purge_recycle_entry(name, expected, relative),
            Self::Worker(value) => value.purge_recycle_entry(name, expected, relative) }
    }
}
