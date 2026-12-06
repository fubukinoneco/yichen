use super::*;

impl LocalFileManager {
    /// Accept the current native browse row, then retain the existing held-file
    /// source. The accepted source is independent of later display-page changes.
    pub fn transfer_source_in_browse_view(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        lease: &LocalFileViewLease,
        entry_ref: &str,
        expected_revision: &str,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSource, FileError> {
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        let listed = self.resolve_browse_entry(actor, entry_ref, &scope, now)?;
        let source = self.transfer_source(actor, entry_ref, expected_revision, limits, now)?;
        if self.resolve_browse_entry(actor, entry_ref, &scope, now)? != listed {
            return Err(FileError::Conflict);
        }
        source.qualify_current_read(&source.object)?;
        Ok(source)
    }
}

impl LocalFileTransferSource {
    /// Final browse acceptance fence, before the held source becomes a media
    /// lease. Subsequent playback qualifies the source, not the display view.
    pub fn qualify_browse_media_open(
        &self,
        lease: &LocalFileViewLease,
        now: u64,
    ) -> Result<(), FileError> {
        if !self.actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let (scope, _) = self.manager.browse_scope(&self.actor, lease, now)?;
        let actual = self.manager.resolve_browse_entry(&self.actor, &self.object.object_id, &scope, now)?;
        let (_, expected) = self.location.bound()?;
        if &actual != expected {
            return Err(FileError::Conflict);
        }
        self.qualify_current_read(&self.object)
    }
}
