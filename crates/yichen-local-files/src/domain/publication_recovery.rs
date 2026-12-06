use super::*;

impl LocalFileManager {
    /// Recover original publication IDs after a view lost its RAM state. This
    /// native-owner list is metadata only; a dedicated lookup must still prove
    /// the same current original operation before attempting catalog recovery.
    pub fn pending_publications(&self, actor: &TrustedFileActor, request: &LocalFilePendingPublicationsRequest)
        -> Result<LocalFilePendingPublicationsPage, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        self.authorization.action_snapshot(actor)?;
        let owner = actor.task_owner();
        let rows = self.store.pending_publication_page(&owner,
            request.after.as_deref().unwrap_or_default(), request.page_size + 1)?;
        let has_more = rows.len() > usize::from(request.page_size);
        let mut pending = Vec::with_capacity(rows.len().min(usize::from(request.page_size)));
        for row in rows.into_iter().take(usize::from(request.page_size)) {
            validate_operation(&row.operation_id)?;
            if row.effect.operation_id != row.operation_id || row.effect.state != LocalFileEffectState::Applied {
                return Err(FileError::StorageIntegrity);
            }
            if pending.last().is_some_and(|previous: &LocalFilePendingPublication|
                previous.operation_id >= row.operation_id) { return Err(FileError::StorageIntegrity); }
            let (kind, display_name, current) = if let Some(directory) = row.directory {
                let boundary = row.payload.get("sharing_boundary");
                let binding = row.payload.get("directory_binding");
                let original: crate::directory_publication::DirectoryPublication = serde_json::from_value(boundary
                    .or(binding).or_else(|| row.payload.get("directory_publication")).cloned().ok_or(FileError::StorageIntegrity)?)
                    .map_err(|_| FileError::StorageIntegrity)?;
                if original.anchor_id != directory.anchor_id
                    || directory.pending_catalog_actor.as_deref() != Some(owner.as_str())
                    || directory.pending_catalog_operation.as_deref() != Some(row.operation_id.as_str()) {
                    return Err(FileError::StorageIntegrity);
                }
                let expected = if binding.is_some() {
                    directory_binding::registered_binding(&original, row.effect.accepted_sequence)?
                } else { original.clone() };
                let current = binding.is_some() && self.permission_current(&directory)? && directory == expected
                    && directory.root_generation == row.root.security_generation && row.root.identity_quarantine.is_none()
                    && row.root.source_kind == crate::RootSourceKind::MappedDrive;
                let kind = if binding.is_some() { LocalFilePublicationKind::DirectoryBinding } else if boundary.is_some() {
                    if directory.sharing_stopped { LocalFilePublicationKind::DirectoryStop } else { LocalFilePublicationKind::DirectoryRestore }
                } else { LocalFilePublicationKind::Directory };
                (kind, publications::location(&original)?.display_name, current)
            } else {
                let original: LocalFilePublishRootRequest = serde_json::from_value(row.payload
                    .get("root_publication").cloned().ok_or(FileError::StorageIntegrity)?)
                    .map_err(|_| FileError::StorageIntegrity)?;
                original.validate().map_err(|_| FileError::StorageIntegrity)?;
                if original.operation_id != row.operation_id || original.root_id != row.root.root_id
                    || row.root.pending_publication.as_ref().is_none_or(|pending|
                        pending.actor_binding != owner || pending.operation_id != row.operation_id) {
                    return Err(FileError::StorageIntegrity);
                }
                let current = false;
                (LocalFilePublicationKind::Root, original.shared_display_name, current)
            };
            pending.push(LocalFilePendingPublication { kind, operation_id: row.operation_id, display_name,
                effect_state: LocalFileEffectState::Applied,
                availability: if current { LocalFileAvailability::Unchecked } else { LocalFileAvailability::Unavailable } });
        }
        self.authorization.action_snapshot(actor)?;
        let next_after = has_more.then(|| pending.last().expect("positive page size").operation_id.clone());
        Ok(LocalFilePendingPublicationsPage { pending, next_after })
    }

    /// The original effect is already terminal. Only its still-owned pending
    /// publication metadata may re-enter A1 X, never native IO or effect intake.
    pub(super) fn recover_publication_operation(&self, actor: &TrustedFileActor, intent: &StoredIntent,
        effect: &LocalFileEffectReceipt, pending: &mut dyn FnMut() -> Result<bool, FileError>)
        -> Result<bool, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        if effect.state != LocalFileEffectState::Applied || !pending()? { return Ok(false); }
        let receipt = self.authorization.fenced_root_change(actor, true, &mut || {
            let current = self.store.load(&intent.actor_binding, &intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
            if current.state != LocalFileEffectState::Applied || current.request_digest != intent.request_digest
                || current.payload != intent.payload || current.receipt.as_ref() != Some(effect)
                || !pending()? { return Err(FileError::Conflict); }
            // The adapter projects only this receipt's original operation.
            Ok(effect.clone())
        })?;
        if receipt != *effect { return Err(FileError::EffectUncertain); }
        Ok(true)
    }
}
