use super::*;

fn digest(value: &impl Serialize) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(value).map_err(|_| FileError::InvalidRequest)?)))
}

fn shortcut_id(id: &str) -> Result<(), FileError> {
    if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return Err(FileError::InvalidRequest);
    }
    Ok(())
}

impl LocalFileManager {
    /// Lists only the caller's saved metadata. Availability is deliberately
    /// checked on click, not by background stat/volume/route probes.
    pub fn file_shortcuts(&self, actor: &TrustedFileActor) -> Result<Vec<LocalFileShortcutView>, FileError> {
        self.check_actor(actor)?;
        self.authorization.action_snapshot(actor)?;
        self.store.navigation_shortcuts(&actor.navigation_owner())
    }
    pub fn save_file_shortcut(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        request: &LocalFileShortcutSaveRequest, now: u64) -> Result<(LocalFileShortcutView, bool), FileError> {
        self.check_actor(actor)?;
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        lease.validate().map_err(|_| FileError::InvalidRequest)?;
        let owner = actor.navigation_owner();
        let request_digest = digest(&("save", lease, request))?;
        self.authorization.action_snapshot(actor)?;
        if let Some(value) = self.store.navigation_shortcut_replay(&owner, &request.operation_id, &request_digest)? {
            return serde_json::from_value(value).map(|view| (view, true)).map_err(|_| FileError::StorageIntegrity);
        }
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        let mut entry = self.resolve_browse_entry(actor, &request.directory_ref, &scope, now)?;
        if !entry.snapshot.directory || object_revision(entry.snapshot) != request.expected_revision {
            return Err(FileError::StaleReference);
        }
        self.registry.lock().map_err(|_| FileError::Unavailable)?
            .check_browse_bookmark(&actor.binding(), &scope, Some(&entry), now)?;
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        let target = self.target(&root, &entry);
        let snapshot = self.authorization.action_snapshot(actor)?;
        let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List)?;
        let actual: StoredSnapshot = if actor.is_local_owner() {
            self.owner_directory_for_browse(actor, &scope, &root, &entry, read.as_ref(), now)?.1
        } else {
            self.open_directory_for_view(actor, &root, &entry, read.as_ref())?.snapshot()?.into()
        };
        if actual.identity != entry.snapshot.identity || actual.creation_time != entry.snapshot.creation_time {
            return Err(FileError::StaleReference);
        }
        self.recheck_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
        self.registry.lock().map_err(|_| FileError::Unavailable)?
            .check_browse_bookmark(&actor.binding(), &scope, Some(&entry), now)?;
        entry.snapshot = actual;
        let location = serde_json::to_value(entry).map_err(|_| FileError::StorageIntegrity)?;
        let view = LocalFileShortcutView { shortcut_id: token()?, display_name: request.display_name.clone() };
        self.store.save_navigation_shortcut(&owner, &request.operation_id, &request_digest, &view, &location, now)
    }
    /// Original receipt only. A missing row remains unknown and never enters
    /// browse qualification or submits the old operation again.
    pub fn lookup_saved_file_shortcut(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        request: &LocalFileShortcutSaveRequest) -> Result<Option<LocalFileShortcutView>, FileError> {
        self.check_actor(actor)?;
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        lease.validate().map_err(|_| FileError::InvalidRequest)?;
        self.authorization.action_snapshot(actor)?;
        self.store.navigation_shortcut_replay(&actor.navigation_owner(), &request.operation_id,
            &digest(&("save", lease, request))?)?.map(|value|
                serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)).transpose()
    }
    pub fn delete_file_shortcut(&self, actor: &TrustedFileActor, request: &LocalFileShortcutDeleteRequest)
        -> Result<bool, FileError> {
        self.check_actor(actor)?;
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        self.authorization.action_snapshot(actor)?;
        self.store.delete_navigation_shortcut(&actor.navigation_owner(), &request.operation_id,
            &digest(&("delete", request))?, &request.shortcut_id)
    }
    pub fn open_file_shortcut(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, id: &str, now: u64)
        -> Result<LocalFileViewDirectory, FileError> {
        self.check_actor(actor)?;
        shortcut_id(id)?;
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        let mut entry: BoundEntry = serde_json::from_value(self.store.navigation_shortcut(&actor.navigation_owner(), id)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        if !entry.snapshot.directory || entry.path.len() > 512 { return Err(FileError::StorageIntegrity); }
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        let target = self.target(&root, &entry);
        let snapshot = self.authorization.action_snapshot(actor)?;
        let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List)?;
        let current = self.registry.lock().map_err(|_| FileError::Unavailable)?.browse_views.get(&scope.view_ref)
            .and_then(|view| view.bookmark.as_ref().map(|(entry, _)| entry.clone()));
        let owner = if actor.is_local_owner() {
            let directory = self.capture_owner_browse_lineage(actor, &root, &entry, read.as_ref())?;
            let actual = self.validate_owner_browse_lineage(actor, &scope, current.as_ref(), &entry, &directory, read.as_ref(), now)?;
            let (directory, refreshed) = directory.refreshed(&root, &entry, actual)?;
            entry = refreshed;
            Some(BrowseDirectoryReplacement { expected_bookmark: current, directory })
        } else {
            let actual: StoredSnapshot = self.open_directory_for_view(actor, &root, &entry, read.as_ref())?.snapshot()?.into();
            if actual.identity != entry.snapshot.identity || actual.creation_time != entry.snapshot.creation_time {
                return Err(FileError::StaleReference);
            }
            entry.snapshot = actual;
            None
        };
        self.recheck_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
        let name = entry.path.last().map(|component| display_name(&OsString::from_wide(&component.name)))
            .unwrap_or(if actor.is_local_owner() { root.label.clone() } else { root.shared_name()? });
        self.replace_directory_browse_page(actor, entry, name, &scope, owner, now)
    }
}
