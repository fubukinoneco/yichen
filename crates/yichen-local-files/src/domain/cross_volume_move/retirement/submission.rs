use super::*;

impl LocalFileManager {
    pub fn retire_unaccepted_cross_volume_move_cache(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        context: &AuthenticatedTransferContext,
        lease: &mut yichen_transfer::CanonicalTransferWorkerLease,
    ) -> Result<(), FileError> {
        self.check_transfer_context(actor, context)?;
        let Some(intent) = self
            .store
            .load(&actor.task_owner(), &request.operation_id)?
        else {
            return Ok(());
        };
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ));
        if intent.request_digest != digest || intent.state != LocalFileEffectState::Rejected {
            return Err(FileError::EffectUncertain);
        }
        let value = intent
            .payload
            .get("cross_volume_file_move")
            .or_else(|| intent.payload.get("cross_volume_directory_move"));
        let Some(value) = value else { return Ok(()) };
        let descriptor: UnifiedTransferDescriptor =
            serde_json::from_value(value["descriptor"].clone())
                .map_err(|_| FileError::StorageIntegrity)?;
        if self.store.client()?.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_json->>'operation_id'=$2 AND preparation_completed)",&[&actor.task_owner(),&request.operation_id]).map_err(db)?.get::<_,bool>(0){return Ok(())}
        self.retire_cross_volume_move_cache_after_runner_stopped(actor, context, &descriptor, lease)
    }
    /// The trusted caller owns the original lease and has closed every IO
    /// range. Known failure is proved from original child receipts, not wire
    /// progress or current filesystem coincidence.
    pub fn retire_cross_volume_move_cache_after_runner_stopped(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        lease: &mut yichen_transfer::CanonicalTransferWorkerLease,
    ) -> Result<(), FileError> {
        lease
            .check_original_identity(&descriptor.identity)
            .map_err(|_| FileError::EffectUncertain)?;
        self.check_transfer_context(actor, context)?;
        let operation = &descriptor.identity.idempotency_key;
        let outcome = self.lookup_cross_volume_file_move_result(actor, descriptor, context)?;
        if outcome.destination_applied {
            return Ok(());
        }
        if outcome.effect.state != LocalFileEffectState::Rejected {
            return Err(FileError::EffectUncertain);
        }
        if let Some(row)=self.store.client()?.query_opt("SELECT s.retirement_intent_json,d.manifest_digest,s.staging_id,s.operation_id FROM yichen_local_files.staging s JOIN yichen_local_files.directory_effects d ON d.actor_binding=s.actor_binding AND d.operation_id=$2 WHERE s.actor_binding=$1 AND s.preparation_json->>'operation_id'=$2 AND s.descriptor_json=$3 AND s.retirement_effect_id IS NOT NULL",&[&actor.task_owner(),operation,&json!(descriptor)]).map_err(db)?{
            let value:Value=row.get(0);let original:CacheRetirement=serde_json::from_value(value["receiver_retirement"].clone()).map_err(|_|FileError::StorageIntegrity)?;
            original.validate()?;
            let authorization=self.capture_cross_volume_move_authorization(actor,descriptor,context)?;
            if original.actor!=actor.task_owner()||original.original_operation!=*operation||original.descriptor!=*descriptor
                ||original.context!=*context||original.manifest_digest!=row.get::<_,String>(1)
                ||original.root!=*authorization.destination_root()
                ||original.staging!=row.get::<_,String>(2)||Some(&original.staging_operation)!=row.get::<_,Option<String>>(3).as_ref(){return Err(FileError::StorageIntegrity)}
            return self.dispatch_cache_retirement(actor,&original,lease);
        }
        let (root, staging, staging_operation, digest, mut entries) =
            if directory::is_operation(self, actor, operation)? {
                directory::cache_entries(self, actor, context, descriptor)?
            } else {
                let (_, plan) = self
                    .store
                    .cross_volume_plan(&actor.task_owner(), operation)?;
                self.check_move_descriptor_identity(actor, &plan, descriptor, context)?;
                let result = self.store.cross_volume_result(&plan)?;
                if result.destination_applied {
                    return Ok(());
                }
                if result.effect.state != LocalFileEffectState::Rejected {
                    return Err(FileError::EffectUncertain);
                }
                let binding = self.store.cross_volume_stage(&plan)?;
                let known = binding
                    .metadata()
                    .map_or(binding.initial(), |proof| proof.after);
                let entry = owned_file(
                    self,
                    &plan.destination_root,
                    &plan.stage_name,
                    known,
                    plan.metadata.total_bytes,
                )?;
                (
                    plan.destination_root.clone(),
                    plan.staging_id.clone(),
                    plan.staging_operation.clone(),
                    plan.digest()?,
                    vec![entry],
                )
            };
        if entries.is_empty() {
            return Ok(());
        }
        let retirement =
            phase_operation(&actor.task_owner(), operation, &digest, "cache_retirement")?;
        for (index, entry) in entries.iter_mut().enumerate() {
            entry.operation = phase_operation(
                &actor.task_owner(),
                operation,
                &digest,
                &format!("cache.{index}"),
            )?;
        }
        let plan = CacheRetirement {
            version: 1,
            kind: "cross_volume_move_staging_retirement".into(),
            actor: actor.task_owner(),
            operation: retirement,
            original_operation: operation.clone(),
            staging,
            staging_operation,
            manifest_digest: digest,
            root,
            descriptor: descriptor.clone(),
            context: context.clone(),
            entries,
        };
        plan.validate()?;
        self.store.reserve_cache_retirement(&plan)?;
        self.dispatch_cache_retirement(actor, &plan, lease)
    }
}
