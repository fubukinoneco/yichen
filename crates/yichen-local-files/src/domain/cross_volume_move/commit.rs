use super::*;
use serde_json::{json, Value};

impl FileMoveTransferSink {
    fn phase_intent(&self, ordinal: usize, sha256: &str) -> Result<StoredIntent, FileError> {
        validate_transfer_sha256(sha256).map_err(|_| FileError::InvalidRequest)?;
        let mut payload = json!({"move_operation":self.plan.operation_id,"move_phase":ordinal,
            "move_manifest_digest":self.plan.digest()?,"descriptor":self.plan.descriptor,"sha256":sha256,
            "storage_owner":self.manager.host.owner_person_id});
        if ordinal == 3 {
            payload["action"] = json!(ServerFileAction::MoveRename);
            payload["source"] =
                serde_json::to_value(&self.plan.source).map_err(|_| FileError::StorageIntegrity)?;
        }
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(&payload).map_err(|_| FileError::StorageIntegrity)?,
        ));
        Ok(StoredIntent {
            actor_binding: self.plan.actor_binding.clone(),
            operation_id: self.plan.phase_operation(ordinal)?.into(),
            request_digest: digest,
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })
    }

    fn run_phase(
        &mut self,
        ordinal: usize,
        sha256: &str,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
        mut effect: impl FnMut(
            &mut Self,
            &StoredIntent,
            &mut Transaction<'_>,
        ) -> Result<Value, FileError>,
    ) -> Result<(), FileError> {
        let manager = self.manager.clone();
        let actor = self.actor.clone();
        let plan = self.plan.clone();
        let intent = manager
            .store
            .prepare(&self.phase_intent(ordinal, sha256)?)?;
        if intent.receipt.is_some() {
            return phase_outcome(&intent);
        }
        if intent.state != LocalFileEffectState::Prepared || intent.accepted_sequence.is_some() {
            return Err(FileError::EffectUncertain);
        }
        let result = manager.with_ordered_file_effect(&actor, &intent, |admitted| {
            // The canonical guard is outside A1, after the actual FIFO wait.
            guard
                .authorize(context, &plan.descriptor, AuthorizationPoint::Commit)
                .map_err(file_error_from_core)?;
            manager.check_move_descriptor_identity(&actor, &plan, &plan.descriptor, context)?;
            let checks = manager.check_cross_volume_move(&actor, &plan)?;
            manager
                .authorization
                .fenced_effect(&actor, &checks, &mut || {
                    manager.store.with_effect_transaction(|tx| {
                        storage::lock_roots(tx, &plan)?;
                        let _effect = manager.effect.lock().map_err(|_| FileError::Unavailable)?;
                        let evidence = effect(self, admitted, tx)?;
                        let failure: Option<LocalFileEffectFailure> = evidence
                            .get("known_refusal")
                            .cloned()
                            .map(serde_json::from_value)
                            .transpose()
                            .map_err(|_| FileError::StorageIntegrity)?;
                        let receipt = LocalFileEffectReceipt {
                            operation_id: admitted.operation_id.clone(),
                            state: if failure.is_some() {
                                LocalFileEffectState::Rejected
                            } else {
                                LocalFileEffectState::Applied
                            },
                            accepted_sequence: admitted.accepted_sequence,
                            failure,
                            entry: None,
                            recycle_id: (ordinal == 3 && failure.is_none())
                                .then(|| plan.recycle_id.clone()),
                        };
                        PostgresLocalFileStore::finish_cross_volume_phase(
                            tx, admitted, &plan, ordinal, &evidence, &receipt,
                        )?;
                        Ok(receipt)
                    })
                })
        });
        match result {
            Ok(receipt) if receipt.state == LocalFileEffectState::Applied => Ok(()),
            Ok(receipt) if receipt.state == LocalFileEffectState::Rejected => Err(
                crate::storage::failure_error(receipt.failure.ok_or(FileError::StorageIntegrity)?),
            ),
            Ok(_) => Err(FileError::EffectUncertain),
            Err(error) => {
                // A lost reply can be resolved only by this same phase's
                // durable receipt. Never invoke the native closure a second time.
                let stored = manager
                    .store
                    .load(&plan.actor_binding, &intent.operation_id)?
                    .ok_or(FileError::EffectUncertain)?;
                if stored.receipt.is_some() {
                    phase_outcome(&stored)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn qualify_verified_stage(
        &mut self,
        sha256: &str,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<(), FileError> {
        self.verification
            .require_complete(self.plan.metadata.total_bytes, sha256)?;
        guard
            .authorize(context, &self.plan.descriptor, AuthorizationPoint::Commit)
            .map_err(file_error_from_core)?;
        let current =
            self.qualify_byte(&self.plan.descriptor, &self.plan.staging_id, Some(context))?;
        self.verification
            .require_current(0, self.plan.metadata.total_bytes, current)
    }

    pub(super) fn commit_move(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        sha256: &str,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<(), FileError> {
        self.manager.check_move_descriptor_identity(
            &self.actor,
            &self.plan,
            descriptor,
            context,
        )?;
        if self
            .manager
            .store
            .cross_volume_transfer_receipt(&self.plan)?
            .is_some()
        {
            return Ok(());
        }
        guard
            .authorize(context, descriptor, AuthorizationPoint::Commit)
            .map_err(file_error_from_core)?;
        // Reuse this sink's actual canonical readback, not a supplied digest.
        // Exact version fences replace a redundant second whole-stage read.
        self.qualify_verified_stage(sha256, context, guard)?;
        self.run_phase(1, sha256, context, guard, |sink, admitted, _tx| {
            let plan = sink.plan.clone();
            sink.manager.check_move_public_parents(&sink.actor, &plan)?;
            sink.source
                .lock()
                .map_err(|_| FileError::Unavailable)?
                .as_ref()
                .ok_or(FileError::EffectUncertain)?
                .verify_metadata(plan.metadata_digest)?;
            let stage = sink.stage.as_ref().ok_or(FileError::EffectUncertain)?;
            let before: StoredSnapshot = stage.snapshot()?.into();
            sink.verification
                .require_current(0, plan.metadata.total_bytes, before)?;
            sink.manager.store.start_cross_volume_phase(
                admitted,
                &plan,
                1,
                &json!({"before":before,"sha256":sha256,"metadata_digest":plan.metadata_digest}),
            )?;
            let ready = match sink
                .stage
                .take()
                .ok_or(FileError::EffectUncertain)?
                .apply_metadata(plan.metadata_digest)
            {
                Ok(ready) => ready,
                Err(error) => {
                    if let Some(refused) = native_refusal(error) {
                        sink.manager
                            .store
                            .refuse_cross_volume_phase(admitted, &plan, 1, refused)?;
                        return Err(refused);
                    }
                    return Err(FileError::EffectUncertain);
                }
            };
            let proof = StoredMetadataProof::from(
                ready
                    .metadata_proof()
                    .map_err(|_| FileError::EffectUncertain)?,
            );
            sink.ready = Some(ready);
            Ok(json!({"metadata_proof":proof,"sha256":sha256}))
        })?;
        let binding = self.manager.store.cross_volume_stage(&self.plan)?;
        if binding.sha256() != Some(sha256) {
            return Err(FileError::Conflict);
        }
        if self.ready.is_none() {
            // An original Applied metadata receipt can reopen that exact known
            // entity. Unknown metadata is never reconstructed by coincidence.
            let private = self.manager.open_private(&self.plan.destination_root)?;
            self.ready = Some(
                private.reopen_move_file_publication_ready(
                    OsStr::new(&self.plan.stage_name),
                    binding
                        .metadata()
                        .ok_or(FileError::EffectUncertain)?
                        .native(),
                    self.plan.metadata.native(),
                    self.plan.metadata.total_bytes,
                )?,
            );
        }
        self.run_phase(2, sha256, context, guard, |sink, admitted, _tx| {
            let plan = sink.plan.clone();
            sink.manager.check_move_public_parents(&sink.actor, &plan)?;
            sink.source
                .lock()
                .map_err(|_| FileError::Unavailable)?
                .as_ref()
                .ok_or(FileError::EffectUncertain)?
                .verify_metadata(plan.metadata_digest)?;
            let parent =
                sink.manager
                    .open_directory(&sink.actor, &plan.destination_root, &plan.parent)?;
            match parent
                .metadata_batch(&[OsString::from(&plan.name)])?
                .pop()
                .ok_or(FileError::StorageIntegrity)?
            {
                Err(yichen_file_native::NativeError::NotFound) => {}
                Err(error) => return Err(error.into()),
                Ok(_) => return Err(FileError::Conflict),
            }
            let ready = sink.ready.as_ref().ok_or(FileError::EffectUncertain)?;
            let proof = StoredMetadataProof::from(ready.metadata_proof()?);
            let binding = sink.manager.store.cross_volume_stage(&plan)?;
            if binding.metadata() != Some(proof) || binding.sha256() != Some(sha256) {
                return Err(FileError::Conflict);
            }
            sink.manager.store.start_cross_volume_phase(
                admitted,
                &plan,
                2,
                &json!({"metadata_proof":proof,"sha256":sha256}),
            )?;
            let publication = match sink
                .ready
                .take()
                .ok_or(FileError::EffectUncertain)?
                .publish(&parent, &plan.name, plan.metadata_digest)
            {
                Ok(value) => value,
                Err(error) => {
                    if let Some(refused) = native_refusal(error) {
                        sink.manager
                            .store
                            .refuse_cross_volume_phase(admitted, &plan, 2, refused)?;
                        return Err(refused);
                    }
                    return Err(FileError::EffectUncertain);
                }
            };
            let known = KnownMoveDestination {
                actual: publication.publication.snapshot.into(),
                metadata_check: publication.metadata_check.into(),
                dacl_sha256: publication.publication.dacl_sha256,
                parent_dacl_sha256: publication.publication.parent_dacl_sha256,
            };
            Ok(serde_json::to_value(known).map_err(|_| FileError::StorageIntegrity)?)
        })?;
        let destination = self
            .manager
            .store
            .cross_volume_phase(&self.plan, 2)?
            .ok_or(FileError::EffectUncertain)?;
        if destination.intent.state != LocalFileEffectState::Applied {
            return Err(FileError::EffectUncertain);
        }
        let known: KnownMoveDestination =
            serde_json::from_value(destination.evidence.ok_or(FileError::StorageIntegrity)?)
                .map_err(|_| FileError::StorageIntegrity)?;
        if known.metadata_check != StoredMetadataCheck::Matched {
            // Publication is a known fact, but an incomplete metadata proof
            // cannot authorize retirement of the original complete source.
            return Err(FileError::Conflict);
        }
        self.run_phase(3, sha256, context, guard, |sink, admitted, tx| {
            let plan = sink.plan.clone();
            sink.manager.check_move_public_parents(&sink.actor, &plan)?;
            let source = sink.source.lock().map_err(|_| FileError::Unavailable)?;
            let source = source.as_ref().ok_or(FileError::EffectUncertain)?;
            source.verify_metadata(plan.metadata_digest)?;
            let (private, catalog) = sink.manager.begin_move_recycle(admitted, &plan.source_root,
                &plan.source, &plan.source_parent, &plan.recycle_id)?;
            sink.manager.store.start_cross_volume_phase(admitted, &plan, 3,
                &json!({"original":plan.source.snapshot,"recycle_id":plan.recycle_id,"destination":known,
                    "directory_recycle":catalog.evidence()?}))?;
            let retirement = match source.retire_to(&private, &plan.recycle_id, plan.metadata_digest) {
                Ok(value) => value,
                Err(error) => {
                    if let Some(refused) = native_refusal(error) {
                        PostgresLocalFileStore::finish_move_recycle(tx, admitted, &catalog, None, unix_ms_now())?;
                        return Ok(json!({"known_refusal":crate::storage::error_failure(refused),
                            "directory_recycle":catalog.evidence()?}));
                    }
                    return Err(FileError::EffectUncertain);
                }
            };
            PostgresLocalFileStore::finish_move_recycle(tx, admitted, &catalog,
                Some(retirement.recycled.into()), unix_ms_now())?;
            Ok(serde_json::to_value(KnownMoveSource { actual: retirement.recycled.into(),
                metadata_check: retirement.metadata_check.into(), recycle_id: plan.recycle_id })
                .map_err(|_| FileError::StorageIntegrity)?)
        })?;
        Ok(())
    }
}

fn phase_outcome(intent: &StoredIntent) -> Result<(), FileError> {
    let receipt = intent.receipt.as_ref().ok_or(FileError::EffectUncertain)?;
    if receipt.operation_id != intent.operation_id
        || receipt.state != intent.state
        || receipt.accepted_sequence != intent.accepted_sequence
    {
        return Err(FileError::StorageIntegrity);
    }
    match receipt.state {
        LocalFileEffectState::Applied => Ok(()),
        LocalFileEffectState::Partial
        | LocalFileEffectState::Rejected
        | LocalFileEffectState::Restored => Err(crate::storage::failure_error(
            receipt.failure.ok_or(FileError::StorageIntegrity)?,
        )),
        _ => Err(FileError::EffectUncertain),
    }
}
