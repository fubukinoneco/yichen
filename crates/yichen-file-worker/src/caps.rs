use crate::protocol::{CAP_LIMIT, Cap, Kind, ViewKey};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
use yichen_file_native::{
    NativeDirectory, NativeError, NativeFile, NativePrivateDirectory, ObjectIdentity,
    ObjectSnapshot, WindowsIdentityScheme,
};
mod move_file_streams;

pub(crate) enum Object {
    Directory(NativeDirectory),
    MoveDirectoryStage(NativeDirectory),
    Private(Arc<NativePrivateDirectory>),
    PurgeCursor(yichen_file_native::NativePurgeCursor),
    DisplayCursor(Mutex<yichen_file_native::NativeDisplayCursor>),
    MemberNameSnapshot { native: Mutex<yichen_file_native::NativeMemberNameSnapshot>, view: ViewKey, viewed: bool },
    File(Mutex<NativeFile>),
    MoveFileSource(Mutex<yichen_file_native::NativeMoveFileSource>),
    MoveFileStage(Mutex<yichen_file_native::NativeMoveFileStage>),
    MoveFilePublicationReady(Mutex<yichen_file_native::NativeMoveFilePublicationReady>),
    OwnedStaging {
        native: Mutex<yichen_file_native::NativeOwnedStaging>,
        _origin: Option<Arc<Record>>,
    },
    Overwrite {
        native: Mutex<yichen_file_native::NativeOverwrite>,
        parent: Arc<Record>,
        stage: Arc<Record>,
    },
    #[cfg(test)]
    Test(TestObject),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileReadIdentity {
    pub identity: ObjectIdentity,
    pub birth: i64,
}
pub(crate) struct Record {
    pub root: String,
    pub slow: bool,
    pub kind: Kind,
    pub scheme: WindowsIdentityScheme,
    pub object: Object,
    file_read_identity: OnceLock<FileReadIdentity>,
    // Keep the parent's quota and native chain alive with every descendant.
    _parent: Option<Arc<Record>>,
    _slot: Slot,
}
impl Record {
    pub fn has_move_directory_stage_origin(&self) -> bool {
        self.kind == Kind::MoveDirectoryStage || self._parent.as_ref()
            .is_some_and(|parent| parent.has_move_directory_stage_origin())
    }
    pub fn has_private_stage_origin(&self) -> bool {
        self.kind == Kind::File && self._parent.as_ref().is_some_and(|parent| parent.kind == Kind::PrivateDirectory)
    }
    // Only a successful same-handle native snapshot/read supplies this hint.
    // Current native/A1 proofs are still performed by every actual operation.
    pub fn remember_file_snapshot(&self, snapshot: ObjectSnapshot) {
        if self.kind == Kind::File && !snapshot.directory && snapshot.creation_time > 0
            && snapshot.identity.scheme() == self.scheme
        {
            let _ = self.file_read_identity.set(FileReadIdentity {
                identity: snapshot.identity,
                birth: snapshot.creation_time,
            });
        }
    }
    pub fn file_read_identity(&self, expected: ObjectSnapshot) -> Option<FileReadIdentity> {
        self.file_read_identity.get().copied().filter(|identity| {
            !expected.directory && identity.identity == expected.identity
                && identity.birth == expected.creation_time
        })
    }
}
pub(crate) struct ConsumedFile {
    pub file: NativeFile,
    pub origin: Option<Arc<Record>>,
}
pub(crate) struct Slot(Arc<AtomicUsize>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
struct Table {
    next: u64,
    objects: BTreeMap<u64, Arc<Record>>,
    garbage: Vec<(u64, Arc<Record>)>,
}
#[derive(Clone, Debug)]
pub(crate) struct GarbageCandidate {
    pub id: u64,
    pub slow: bool,
}

fn try_idle<T>(cursor: &Mutex<T>, idle: impl FnOnce(&mut T) -> bool) -> bool {
    let mut cursor = match cursor.try_lock() {
        Ok(cursor) => cursor,
        Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return false,
    };
    idle(&mut cursor)
}

pub(crate) struct CapStore {
    generation: String,
    source: String,
    used: Arc<AtomicUsize>,
    table: Mutex<Table>,
    #[cfg(feature = "worker-proof")]
    create_exit: Mutex<Option<(String, String, u64)>>,
}
impl CapStore {
    pub fn new(generation: String, source: String) -> Self {
        Self {
            generation,
            source,
            used: Arc::new(AtomicUsize::new(0)),
            table: Mutex::new(Table {
                next: 1,
                objects: BTreeMap::new(),
                garbage: Vec::new(),
            }),
            #[cfg(feature = "worker-proof")]
            create_exit: Mutex::new(None),
        }
    }
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
    #[cfg(feature = "worker-proof")]
    pub fn arm_create_exit(
        &self,
        root: String,
        name: String,
        delay_ms: u64,
    ) -> Result<(), NativeError> {
        yichen_file_native::validate_new_name(&name)?;
        if delay_ms > 5_000 {
            return Err(NativeError::LimitExceeded);
        }
        *self
            .create_exit
            .lock()
            .map_err(|_| NativeError::Unavailable)? = Some((root, name, delay_ms));
        Ok(())
    }
    #[cfg(feature = "worker-proof")]
    pub fn take_create_exit(&self, root: &str, name: &str) -> Option<u64> {
        let mut fault = self.create_exit.lock().unwrap_or_else(|p| p.into_inner());
        if fault.as_ref().is_some_and(|v| v.0 == root && v.1 == name) {
            fault.take().map(|v| v.2)
        } else {
            None
        }
    }
    pub fn reserve(&self) -> Result<Slot, NativeError> {
        self.used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < CAP_LIMIT).then_some(n + 1)
            })
            .map_err(|_| NativeError::LimitExceeded)?;
        Ok(Slot(self.used.clone()))
    }
    pub fn insert(
        &self,
        slot: Slot,
        object: Object,
        parent: Option<Arc<Record>>,
        root: String,
        slow: bool,
        scheme: WindowsIdentityScheme,
    ) -> Result<Cap, NativeError> {
        let kind = match &object {
            Object::Directory(_) => Kind::Directory,
            Object::MoveDirectoryStage(_) => Kind::MoveDirectoryStage,
            Object::Private(_) => Kind::PrivateDirectory,
            Object::PurgeCursor(_) => Kind::PurgeCursor,
            Object::DisplayCursor(_) => Kind::DisplayCursor,
            Object::MemberNameSnapshot { .. } => Kind::MemberNameSnapshot,
            Object::File(_) => Kind::File,
            Object::MoveFileSource(_) => Kind::MoveFileSource,
            Object::MoveFileStage(_) => Kind::MoveFileStage,
            Object::MoveFilePublicationReady(_) => Kind::MoveFilePublicationReady,
            Object::OwnedStaging { .. } => Kind::OwnedStaging,
            Object::Overwrite { .. } => Kind::Overwrite,
            #[cfg(test)]
            Object::Test(value) => value.kind,
        };
        let mut table = self.table.lock().map_err(|_| NativeError::Unavailable)?;
        let id = table.next;
        table.next = id.checked_add(1).ok_or(NativeError::LimitExceeded)?;
        table.objects.insert(
            id,
            Arc::new(Record {
                root: root.clone(),
                slow,
                kind,
                scheme,
                object,
                file_read_identity: OnceLock::new(),
                _parent: parent,
                _slot: slot,
            }),
        );
        Ok(Cap {
            generation: self.generation.clone(),
            source: self.source.clone(),
            root,
            id,
            kind,
        })
    }
    pub fn get(&self, cap: &Cap) -> Result<Arc<Record>, NativeError> {
        if !cap.validate(&self.generation, &self.source) {
            return Err(NativeError::Unavailable);
        }
        let table = self.table.lock().map_err(|_| NativeError::Unavailable)?;
        let value = table.objects.get(&cap.id).ok_or(NativeError::Unavailable)?;
        if value.root != cap.root || value.kind != cap.kind {
            return Err(NativeError::AccessDenied);
        }
        Ok(value.clone())
    }

    /// Execution-lane maintenance for bounded browse cursors only. Active cursor
    /// borrows are not interrupted, and no file/private/effect cap is collected.
    pub fn reap_display_cursors(&self, now: Instant) -> usize {
        let retired = {
            let mut table = self.table.lock().unwrap_or_else(|poison| poison.into_inner());
            let expired: Vec<_> = table.objects.iter().filter_map(|(id, record)| {
                let expired = match &record.object {
                    Object::DisplayCursor(cursor) => try_idle(cursor, |cursor| cursor.expire_if_idle(now)),
                    Object::MemberNameSnapshot { native, .. } => try_idle(native, |snapshot| snapshot.is_idle(now)),
                    _ => false,
                };
                expired.then_some(*id)
            }).collect();
            for id in expired {
                if let Some(record) = table.objects.remove(&id) { table.garbage.push((id, record)); }
            }
            let mut retired = Vec::new();
            table.garbage.retain(|(_, record)| {
                if matches!(&record.object, Object::DisplayCursor(_) | Object::MemberNameSnapshot { .. })
                    && Arc::strong_count(record) == 1 {
                    retired.push(record.clone());
                    false
                } else { true }
            });
            retired
        };
        let count = retired.len();
        // Record/native destruction stays off the control/table-lock lane.
        drop(retired);
        count
    }

    /// The caller's one checked borrow and the table must be the only owners.
    /// Invalidate authority atomically; never wait for the garbage lane to
    /// close/reopen a native handle or leave another File writer behind.
    pub fn consume_file(&self, cap: &Cap, original: Arc<Record>) -> Result<ConsumedFile, NativeError> {
        if !cap.validate(&self.generation, &self.source) || cap.kind != Kind::File {
            return Err(NativeError::AccessDenied);
        }
        let removed = {
            let mut table = self.table.lock().map_err(|_| NativeError::Unavailable)?;
            let held = table.objects.get(&cap.id).ok_or(NativeError::Unavailable)?;
            if !Arc::ptr_eq(held, &original) || held.root != cap.root || held.kind != Kind::File
                || !held.has_private_stage_origin() { return Err(NativeError::AccessDenied); }
            if Arc::strong_count(held) != 2 || Arc::weak_count(held) != 0 { return Err(NativeError::Conflict); }
            table.objects.remove(&cap.id).ok_or(NativeError::Unavailable)?
        };
        drop(removed);
        let record = Arc::try_unwrap(original).map_err(|_| NativeError::EffectUncertain)?;
        let Object::File(file) = record.object else { return Err(NativeError::EffectUncertain); };
        Ok(ConsumedFile { file: file.into_inner().map_err(|_| NativeError::EffectUncertain)?, origin: record._parent })
    }
    // Control invalidates the cap immediately but retains its native ownership.
    // Only a separately scheduled execution slot may destroy the last Arc.
    pub fn release(&self, cap: &Cap) {
        if !cap.validate(&self.generation, &self.source) {
            return;
        }
        let mut table = self.table.lock().unwrap_or_else(|p| p.into_inner());
        if table
            .objects
            .get(&cap.id)
            .is_some_and(|v| v.root == cap.root && v.kind == cap.kind)
        {
            if let Some(value) = table.objects.remove(&cap.id) {
                table.garbage.push((cap.id, value));
            }
        }
    }
    pub fn reclaim(&self, id: u64) {
        let garbage = {
            let mut table = self.table.lock().unwrap_or_else(|p| p.into_inner());
            table.garbage.iter().position(|(candidate, value)| {
                *candidate == id && Arc::strong_count(value) == 1
            }).map(|index| table.garbage.swap_remove(index).1)
        };
        drop(garbage);
    }
    pub fn slow(&self, cap: &Cap) -> Result<bool, NativeError> {
        Ok(self.get(cap)?.slow)
    }
    pub fn garbage_candidate(&self, allow_slow: bool) -> Option<GarbageCandidate> {
        let table = self.table.lock().unwrap_or_else(|p| p.into_inner());
        table.garbage.iter().find(|(_, value)| {
            (!value.slow || allow_slow) && Arc::strong_count(value) == 1
        }).map(|(id, value)| GarbageCandidate {
            id: *id,
            slow: value.slow,
        })
    }
}

#[cfg(test)]
pub(crate) struct TestObject {
    pub kind: Kind,
    pub snapshot: Option<ObjectSnapshot>,
    pub on_drop: Option<Box<dyn FnOnce() + Send + Sync>>,
}
#[cfg(test)]
impl Drop for TestObject {
    fn drop(&mut self) {
        if let Some(on_drop) = self.on_drop.take() {
            on_drop();
        }
    }
}
