use super::*;

impl LocalFileManager {
    /// Current-version display/native protection only. The original receipt,
    /// saved source row and catalog provenance remain immutable.
    pub(super) fn refresh_recycled_source(&self, actor: &TrustedFileActor, recycled: &mut RecycledDirectory)
        -> Result<(), FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let receipt = recycled.original.receipt.as_ref().ok_or(FileError::StorageIntegrity)?;
        if recycled.original.state != LocalFileEffectState::Applied || receipt.state != LocalFileEffectState::Applied
            || receipt.operation_id != recycled.original.operation_id
            || receipt.accepted_sequence != recycled.original.accepted_sequence
            || receipt.accepted_sequence.is_none_or(|sequence| sequence == 0)
            || receipt.recycle_id.as_deref() != Some(recycled.plan.recycle_id.as_str())
            || recycled.source_row["state"] != "recycled" { return Err(FileError::StorageIntegrity); }
        let root = self.root(&recycled.source.root_id)?;
        self.check_published(actor, &root)?;
        qualify_writable_root(&root)?;
        if root.security_generation != recycled.source.generation { return Err(FileError::StaleReference); }
        let (private, _) = self.recycle_private(&root, Some(&recycled.plan.private))?;
        let current: StoredSnapshot = private.recycle_purge_snapshot(&OsString::from_wide(
            &recycled.plan.recycle_id.encode_utf16().collect::<Vec<_>>()), recycled.source.snapshot.into())?.into();
        if current.directory != recycled.source.snapshot.directory || current.creation_time <= 0 || current.attributes & 0x400 != 0
            || current.identity != recycled.source.snapshot.identity
            || current.creation_time != recycled.source.snapshot.creation_time { return Err(FileError::StaleReference); }
        drop(private);
        self.check_actor(actor)?;
        let current_root = self.root(&root.root_id)?;
        qualify_writable_root(&current_root)?;
        self.check_published(actor, &current_root)?;
        if current_root.identity != root.identity || current_root.security_generation != root.security_generation
            || current_root.private_control != root.private_control || current_root.network != root.network
            || current_root.trusted_source_utf16 != root.trusted_source_utf16 { return Err(FileError::StaleReference); }
        let fresh = self.store.recycled_directory(&recycled.plan.recycle_id)?.ok_or(FileError::StaleReference)?;
        if fresh.original.actor_binding != recycled.original.actor_binding
            || fresh.original.operation_id != recycled.original.operation_id
            || fresh.original.request_digest != recycled.original.request_digest
            || fresh.original.receipt != recycled.original.receipt
            || fresh.original.accepted_sequence != recycled.original.accepted_sequence
            || fresh.manifest_digest != recycled.manifest_digest || fresh.source_row != recycled.source_row {
            return Err(FileError::Conflict);
        }
        recycled.source.snapshot = current;
        Ok(())
    }
}
