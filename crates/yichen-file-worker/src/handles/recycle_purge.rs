use super::*;
use yichen_file_native::{NativePurgeEntry, NativePurgePage, NativePurgeRemoval};

pub struct RemotePurgeCursor {
    held: Arc<Held>,
    root_snapshot: ObjectSnapshot,
    directory_snapshot: ObjectSnapshot,
}

fn valid_identity(identity: ObjectIdentity) -> bool {
    match identity {
        ObjectIdentity::WindowsFileId128 { volume, file_id } => volume != 0 && file_id != [0; 16],
        ObjectIdentity::WindowsFileIndex64 { volume, file_index } => volume != 0 && file_index != 0,
    }
}

fn same_root(actual: ObjectSnapshot, expected: ObjectSnapshot, scheme: WindowsIdentityScheme) -> bool {
    actual.directory == expected.directory && expected.creation_time > 0
        && actual.identity == expected.identity && actual.creation_time == expected.creation_time
        && expected.identity.scheme() == scheme && actual.identity.scheme() == scheme
        && valid_identity(actual.identity)
        && expected.attributes & 0x400 == 0 && actual.attributes & 0x400 == 0
}

impl RemotePrivateDirectory {
    pub fn recycle_purge_snapshot(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<ObjectSnapshot, NativeError> {
        let actual = snapshot(self.held.worker.call(Command::PurgeSnapshot { cap: self.held.cap.clone(),
            name: wire::wide(name), expected: expected.into() }, Vec::new(), None)?)?;
        if !same_root(actual, expected, self.held.scheme) { return Err(NativeError::Unavailable); }
        Ok(actual)
    }

    pub fn open_recycle_purge_cursor(&self, name: &OsStr, expected: ObjectSnapshot, relative: &[NativePurgeEntry])
        -> Result<RemotePurgeCursor, NativeError> {
        let mut response = self.held.worker.call(Command::OpenPurgeCursor { cap: self.held.cap.clone(),
            name: wire::wide(name), expected: expected.into(), relative: relative.iter().map(Into::into).collect() }, Vec::new(), None)?;
        let (cap, scheme, root_snapshot, directory_snapshot) = match &response.frame.header {
            Header::Reply { result: Ok(Value::PurgeOpened { cap, scheme, root_snapshot, directory_snapshot }), .. }
                if cap.kind == Kind::PurgeCursor && cap.id != 0 && cap.root == self.held.cap.root
                    && cap.generation == self.held.cap.generation && cap.source == self.held.cap.source =>
                    (cap.clone(), (*scheme).into(), ObjectSnapshot::from(*root_snapshot), ObjectSnapshot::from(*directory_snapshot)),
            _ => return Err(NativeError::Unavailable),
        };
        if scheme != self.held.scheme || !same_root(root_snapshot, expected, self.held.scheme) || !directory_snapshot.directory
            || directory_snapshot.creation_time <= 0 || directory_snapshot.attributes & 0x400 != 0
            || directory_snapshot.identity.scheme() != scheme
            || directory_snapshot.identity.volume() != root_snapshot.identity.volume()
            || relative.last().is_some_and(|entry| entry.snapshot != directory_snapshot)
            || (relative.is_empty() && root_snapshot != directory_snapshot) {
            return Err(NativeError::Unavailable);
        }
        let held = Arc::new(Held { worker: self.held.worker.clone(), cap, scheme });
        response.claim_opened();
        Ok(RemotePurgeCursor { held, root_snapshot, directory_snapshot })
    }

    pub fn purge_recycle_entry(&self, name: &OsStr, expected: ObjectSnapshot, relative: &[NativePurgeEntry])
        -> Result<NativePurgeRemoval, NativeError> {
        let response = self.held.worker.call(Command::PurgeEntry { cap: self.held.cap.clone(), name: wire::wide(name),
            expected: expected.into(), relative: relative.iter().map(Into::into).collect() }, Vec::new(), None)?;
        let removal: NativePurgeRemoval = match response.frame.header {
            Header::Reply { result: Ok(Value::PurgeRemoved { removal }), .. } => removal.into(),
            _ => return Err(NativeError::EffectUncertain),
        };
        let remaining = match removal {
            NativePurgeRemoval::Removed { remaining_root } => remaining_root,
            NativePurgeRemoval::Refused { remaining_root, .. } => Some(remaining_root),
        };
        if remaining.is_some_and(|snapshot| !same_root(snapshot, expected, self.held.scheme))
            || (matches!(removal, NativePurgeRemoval::Removed { .. }) && remaining.is_none() != relative.is_empty()) {
            return Err(NativeError::EffectUncertain);
        }
        Ok(removal)
    }
}

impl RemotePurgeCursor {
    pub fn root_snapshot(&self) -> ObjectSnapshot { self.root_snapshot }
    pub fn directory_snapshot(&self) -> ObjectSnapshot { self.directory_snapshot }
    pub fn next_page(&self, limit: usize) -> Result<NativePurgePage, NativeError> {
        if limit == 0 || limit > yichen_file_native::PURGE_PAGE_LIMIT { return Err(NativeError::LimitExceeded); }
        let response = self.held.worker.call(Command::NextPurgePage { cap: self.held.cap.clone(), limit }, Vec::new(), None)?;
        match &response.frame.header {
            Header::Reply { result: Ok(Value::PurgePage { page }), .. } if page.entries.len() <= limit
                && page.entries.iter().all(|entry| {
                    let snapshot: ObjectSnapshot = entry.snapshot.into();
                    valid_identity(snapshot.identity) && snapshot.identity.scheme() == self.held.scheme
                        && snapshot.identity.volume() == self.directory_snapshot.identity.volume()
                        && snapshot.creation_time > 0 && !entry.name.is_empty() && entry.name.len() <= 32_000
                        && !entry.name.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92))
                        && entry.name != [46] && entry.name != [46, 46]
                        && (self.held.scheme != WindowsIdentityScheme::WindowsFileIndex64
                            || (entry.reparse_tag == 0 && snapshot.attributes & 0x400 == 0))
                }) => Ok(page.clone().into()),
            _ => Err(NativeError::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn purge_reply_uses_the_original_scheme_and_birth_not_an_id128_substitution() {
        let snapshot = ObjectSnapshot { identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 },
            directory: true, length: 0, creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x10 };
        assert!(same_root(snapshot, snapshot, WindowsIdentityScheme::WindowsFileIndex64));
        assert!(!same_root(snapshot, snapshot, WindowsIdentityScheme::WindowsFileId128));
        assert!(!same_root(ObjectSnapshot { creation_time: 2, ..snapshot }, snapshot,
            WindowsIdentityScheme::WindowsFileIndex64));
    }
}
