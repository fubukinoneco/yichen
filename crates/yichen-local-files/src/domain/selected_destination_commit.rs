use super::*;
use crate::private_control::PrivateControlLocation;

impl LocalFileTransferSink {
    pub(super) fn commit_selected_destination(&mut self, descriptor: &UnifiedTransferDescriptor,
        sha256: &str, context: &AuthenticatedTransferContext, intent: &StoredIntent)
        -> Result<TransferCommitReceipt, FileError> {
        if !self.actor.is_local_owner() || !self.receiving_download { return Err(FileError::Denied); }
        let manager = self.manager.clone();
        let actor = self.actor.clone();
        let binding = self.binding.clone();
        let destination = binding.destination.selected().ok_or(FileError::StorageIntegrity)?;
        let held = self.selected_destination.as_ref().ok_or(FileError::StorageIntegrity)?;
        let verified = self.file.snapshot()?;
        check_staging_entity(&binding, verified.into())?;
        manager.with_ordered_file_effect(&actor, intent, |admitted| manager.authorization.fenced_effect(&actor, &[], &mut || {
            manager.store.with_effect_transaction(|tx| {
                // A reused bound slot keeps the original root lock order. A
                // selected-parent slot has no root or remotely assignable scope.
                if let PrivateControlLocation::BoundRoot { root_id, .. } = &held.reservation.location {
                    root_lock(tx, root_id)?;
                }
                let _effect = manager.effect.lock().map_err(|_| FileError::Unavailable)?;
                manager.check_selected_destination_held(&actor, destination, held, Some(&binding.name))?;
                let stored = manager.store.load(&admitted.actor_binding, &admitted.operation_id)?
                    .ok_or(FileError::StorageIntegrity)?;
                if let Some(receipt) = stored.receipt { return Ok(receipt); }
                if stored.state != LocalFileEffectState::Prepared { return Err(FileError::EffectUncertain); }
                if self.file.snapshot()? != verified { return Err(FileError::Conflict); }
                self.check_source(descriptor, AuthorizationPoint::Commit)?;
                manager.store.require_live_receiver(&self.staging_id, &binding.owner_binding)?;
                let evidence = serde_json::json!({"stage_identity":binding.stage_identity,
                    "selected_destination":destination,"sha256":sha256,"total_bytes":descriptor.total_bytes});
                manager.store.start_effect(admitted, &evidence)?;
                let publication = match self.file.publish_new_file(&held.parent, &binding.name, verified) {
                    Ok(publication) => publication,
                    Err(error) => {
                        if let Some(refusal) = native_refusal(error) {
                            manager.store.reject_native_refusal(admitted, refusal)?;
                            return Err(refusal);
                        }
                        return Err(FileError::EffectUncertain);
                    }
                };
                let actual: StoredSnapshot = publication.snapshot.into();
                let receipt = LocalFileEffectReceipt { operation_id: admitted.operation_id.clone(),
                    state: LocalFileEffectState::Applied, accepted_sequence: admitted.accepted_sequence,
                    failure: None, entry: None, recycle_id: None };
                PostgresLocalFileStore::finish(tx, admitted, &receipt, &serde_json::json!({"intent":evidence,"actual":actual,
                    "publication_security":{"dacl_sha256":publication.dacl_sha256,"parent_dacl_sha256":publication.parent_dacl_sha256}}))?;
                Ok(receipt)
            })
        }))?;
        let stored = manager.store.load(&actor.task_owner(), &intent.operation_id)?.ok_or(FileError::EffectUncertain)?;
        self.transfer_receipt(descriptor, context, sha256, &stored)
    }
}
