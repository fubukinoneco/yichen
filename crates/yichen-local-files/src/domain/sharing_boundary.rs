use super::*;
use crate::directory_publication::DirectoryPublication;

impl LocalFileManager {
    /// Stop/Restore is no longer a second directory permission authority.
    pub fn set_directory_sharing(&self, actor: &TrustedFileActor, request: &LocalFileDirectorySharingRequest, _now: u64)
        -> Result<LocalFileDirectorySharingReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        Err(FileError::Unavailable)
    }

    /// Historical original receipt only; no catalog ACK or effect replay.
    pub fn lookup_directory_sharing(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<Option<LocalFileDirectorySharingReceipt>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        let Some(intent) = self.store.load(&actor.task_owner(), operation)? else { return Ok(None); };
        let original: DirectoryPublication = serde_json::from_value(intent.payload.get("sharing_boundary").cloned()
            .ok_or(FileError::InvalidRequest)?).map_err(|_| FileError::StorageIntegrity)?;
        original.validate()?;
        let effect = self.lookup_effect(actor, operation)?.ok_or(FileError::StorageIntegrity)?;
        let pending = self.store.directory_publication(&original.anchor_id)?.is_some_and(|current|
            current.pending_catalog_actor.as_deref() == Some(intent.actor_binding.as_str())
                && current.pending_catalog_operation.as_deref() == Some(operation));
        let catalog_state = if effect.state == LocalFileEffectState::Applied && !pending {
            LocalFileDirectoryCatalogState::Retired
        } else { LocalFileDirectoryCatalogState::Pending };
        Ok(Some(LocalFileDirectorySharingReceipt { effect, catalog_state,
            stopped: original.sharing_stopped, sharing_revision: original.sharing_revision }))
    }
}
