use super::*;

impl LocalFileManager {
    /// This returns the original known preparation only. It creates neither a
    /// fresh stage nor a canonical task, and grants no ordinary copy port.
    pub fn lookup_cross_volume_file_move_preparation(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<LocalFileMovePreparationFacts>, FileError> {
        self.check_transfer_context(actor, context)?;
        validate_operation(&request.operation_id)?;
        let Some(intent) = self
            .store
            .load(&actor.task_owner(), &request.operation_id)?
        else {
            return Ok(None);
        };
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ));
        if intent.request_digest != digest {
            return Err(FileError::Conflict);
        }
        if directory::is_operation(self, actor, &request.operation_id)? {
            return directory::preparation(self, actor, request, context);
        }
        let (_, plan) = self
            .store
            .cross_volume_plan(&actor.task_owner(), &request.operation_id)?;
        self.check_move_descriptor_identity(actor, &plan, &plan.descriptor, context)?;
        self.require_move_byte_phase(&plan)?;
        self.store.cross_volume_prepared_link(&plan)?;
        Ok(Some(LocalFileMovePreparationFacts {
            effect: intent.receipt.ok_or(FileError::EffectUncertain)?,
            descriptor: plan.descriptor,
            staging_id: plan.staging_id,
        }))
    }

    pub fn authorize_cross_volume_file_move(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
        point: AuthorizationPoint,
    ) -> Result<(), FileError> {
        if directory::is_operation(self, actor, &descriptor.identity.idempotency_key)? {
            return directory::authorize(self, actor, descriptor, context, point);
        }
        let (_, plan) = self
            .store
            .cross_volume_plan(&actor.task_owner(), &descriptor.identity.idempotency_key)?;
        self.check_move_descriptor_identity(actor, &plan, descriptor, context)?;
        self.store.cross_volume_prepared_link(&plan)?;
        if point != AuthorizationPoint::RecoverReceipt {
            self.check_cross_volume_move(actor, &plan)?;
        }
        Ok(())
    }

    pub fn validate_cross_volume_file_move_task(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        task: &yichen_transfer::CanonicalTransferTask,
    ) -> Result<(), FileError> {
        if directory::is_operation(self, actor, &task.descriptor.identity.idempotency_key)? {
            return directory::validate_task(self, actor, context, task);
        }
        let (_, plan) = self.store.cross_volume_plan(
            &actor.task_owner(),
            &task.descriptor.identity.idempotency_key,
        )?;
        self.check_move_descriptor_identity(actor, &plan, &task.descriptor, context)?;
        let visibility = if actor.is_local_owner() {
            yichen_transfer::TaskVisibility::Private
        } else {
            yichen_transfer::TaskVisibility::Shared
        };
        if task.actor != context.actor
            || task.visibility != visibility
            || task.purpose.is_some()
            || task.request_sha256 != plan.request_digest
            || task.staging_id != plan.staging_id
            || task.accepted_sequence == 0
            || task.receiver_intent.is_some()
            || task.receiver_acceptance.is_some()
        {
            return Err(FileError::StorageIntegrity);
        }
        self.store.cross_volume_prepared_link(&plan)?;
        Ok(())
    }

    pub fn is_cross_volume_file_move_task(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        task: &yichen_transfer::CanonicalTransferTask,
    ) -> Result<bool, FileError> {
        self.check_transfer_context(actor, context)?;
        let Some(intent) = self.store.load(
            &actor.task_owner(),
            &task.descriptor.identity.idempotency_key,
        )?
        else {
            return Ok(false);
        };
        if intent.payload.get("cross_volume_file_move").is_none()
            && intent.payload.get("cross_volume_directory_move").is_none()
        {
            return Ok(false);
        }
        self.validate_cross_volume_file_move_task(actor, context, task)?;
        Ok(true)
    }

    /// Only the original, never-committing byte phase may reopen its held IO.
    /// This checks metadata rows, not current filesystem contents; reopening
    /// and bounded checkpoint readback occur in the original owned worker.
    pub fn qualify_cross_volume_file_move_resume(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        task: &yichen_transfer::CanonicalTransferTask,
    ) -> Result<(), FileError> {
        if directory::is_operation(self, actor, &task.descriptor.identity.idempotency_key)? {
            return directory::qualify_resume(self, actor, context, task);
        }
        self.validate_cross_volume_file_move_task(actor, context, task)?;
        if matches!(
            task.progress.state,
            UnifiedTransferState::Committing
                | UnifiedTransferState::EffectUncertain
                | UnifiedTransferState::Completed
                | UnifiedTransferState::Failed
                | UnifiedTransferState::Cancelled
                | UnifiedTransferState::Revoked
        ) {
            return Err(FileError::Conflict);
        }
        let (_, plan) = self.store.cross_volume_plan(
            &actor.task_owner(),
            &task.descriptor.identity.idempotency_key,
        )?;
        self.require_move_byte_phase(&plan)?;
        Ok(())
    }

    /// The caller already holds the original canonical worker lease. Complete
    /// Prepared linkage and known child facts, not a generic byte-loop error,
    /// decide whether this whole move has a definitive failed outcome.
    pub fn validate_cross_volume_file_move_known_failure(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        task: &yichen_transfer::CanonicalTransferTask,
    ) -> Result<(), FileError> {
        if directory::is_operation(self, actor, &task.descriptor.identity.idempotency_key)? {
            return directory::known_failure(self, actor, context, task);
        }
        self.validate_cross_volume_file_move_task(actor, context, task)?;
        let (_, plan) = self.store.cross_volume_plan(
            &actor.task_owner(),
            &task.descriptor.identity.idempotency_key,
        )?;
        self.store.verify_cross_volume_known_failure(&plan, task)
    }

    /// Public outcome projection reads the original receipts. It never probes
    /// current files or upgrades a prior uncertain native effect.
    pub fn lookup_cross_volume_file_move_result(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<LocalFileMoveResult, FileError> {
        if directory::is_operation(self, actor, &descriptor.identity.idempotency_key)? {
            return directory::result(self, actor, descriptor, context);
        }
        let (_, plan) = self
            .store
            .cross_volume_plan(&actor.task_owner(), &descriptor.identity.idempotency_key)?;
        self.check_move_descriptor_identity(actor, &plan, descriptor, context)?;
        self.store.cross_volume_result(&plan)
    }

    pub fn settle_cross_volume_file_move_after_runner_stopped(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
        lease: &mut yichen_transfer::CanonicalTransferWorkerLease,
        error: Option<FileError>,
    ) -> Result<LocalFileMoveResult, FileError> {
        lease
            .check_original_identity(&descriptor.identity)
            .map_err(|_| FileError::EffectUncertain)?;
        if directory::is_operation(self, actor, &descriptor.identity.idempotency_key)? {
            return directory::settle(self, actor, descriptor, context, error);
        }
        let (_, plan) = self
            .store
            .cross_volume_plan(&actor.task_owner(), &descriptor.identity.idempotency_key)?;
        self.check_move_descriptor_identity(actor, &plan, descriptor, context)?;
        self.store
            .finish_cross_volume_move(&plan, &self.host, context, error)
    }

    pub(super) fn check_move_descriptor(
        &self,
        actor: &TrustedFileActor,
        plan: &CrossVolumeMovePlan,
        descriptor: &UnifiedTransferDescriptor,
        context: Option<&AuthenticatedTransferContext>,
    ) -> Result<(), FileError> {
        if descriptor != &plan.descriptor {
            return Err(FileError::Conflict);
        }
        if let Some(context) = context {
            self.check_transfer_context(actor, context)?;
            if canonical_transfer_identity(&context.source_id, &context.actor, &plan.operation_id)
                .map_err(|_| FileError::InvalidRequest)?
                != descriptor.identity
            {
                return Err(FileError::Denied);
            }
        }
        self.check_cross_volume_move(actor, plan)?;
        Ok(())
    }

    pub(super) fn require_move_byte_phase(
        &self,
        plan: &CrossVolumeMovePlan,
    ) -> Result<storage::MoveStageBinding, FileError> {
        let (parent, stored) = self
            .store
            .cross_volume_plan(&plan.actor_binding, &plan.operation_id)?;
        if stored != *plan {
            return Err(FileError::StorageIntegrity);
        }
        if parent.state != LocalFileEffectState::Prepared
            || parent
                .receipt
                .as_ref()
                .is_none_or(|receipt| receipt.state != LocalFileEffectState::Prepared)
        {
            return Err(
                if matches!(
                    parent.state,
                    LocalFileEffectState::Rejected
                        | LocalFileEffectState::Partial
                        | LocalFileEffectState::Applied
                        | LocalFileEffectState::Restored
                ) {
                    FileError::Conflict
                } else {
                    FileError::EffectUncertain
                },
            );
        }
        for ordinal in 1..4 {
            if self.store.cross_volume_phase(plan, ordinal)?.is_some() {
                return Err(FileError::EffectUncertain);
            }
        }
        let binding = self.store.cross_volume_stage(plan)?;
        if binding.metadata().is_some() {
            return Err(FileError::EffectUncertain);
        }
        Ok(binding)
    }

    fn move_exclusions(
        &self,
        plan: &CrossVolumeMovePlan,
    ) -> Result<Vec<PrivateControlExclusion>, FileError> {
        // The shared helper exempts only this manifest's live move mask. All
        // private roots, unknown other effects and folder relations remain.
        self.private_exclusions_for_move(&plan.actor_binding, &plan.operation_id)
    }

    pub(super) fn check_move_public_parents(
        &self,
        actor: &TrustedFileActor,
        plan: &CrossVolumeMovePlan,
    ) -> Result<(), FileError> {
        let exclusions = self.move_exclusions(plan)?;
        let source_parent = self.open_directory(actor, &plan.source_root, &plan.source_parent)?;
        let leaf = plan.source.path.last().ok_or(FileError::StorageIntegrity)?;
        Self::assert_public_name(&exclusions, source_parent.snapshot()?.into(), &leaf.name)?;
        Self::assert_public_entity(&exclusions, &plan.source.snapshot)?;
        let destination = self.open_directory(actor, &plan.destination_root, &plan.parent)?;
        Self::assert_public_name(
            &exclusions,
            destination.snapshot()?.into(),
            &plan.name.encode_utf16().collect::<Vec<_>>(),
        )?;
        self.open_private(&plan.source_root)?;
        self.open_private(&plan.destination_root)?;
        Ok(())
    }

    /// This only reopens a never-committing original byte phase. Persisted
    /// Committing/Unknown tasks use receipt lookup, never this constructor.
    pub fn resume_cross_volume_file_move(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(LocalFileMoveTransferSource, LocalFileMoveTransferSink), FileError> {
        if directory::is_operation(self, actor, &descriptor.identity.idempotency_key)? {
            return directory::resume(self, actor, descriptor, staging_id, context);
        }
        let (_, plan) = self
            .store
            .cross_volume_plan(&actor.task_owner(), &descriptor.identity.idempotency_key)?;
        self.check_move_descriptor(actor, &plan, descriptor, Some(context))?;
        if staging_id != plan.staging_id {
            return Err(FileError::Conflict);
        }
        let binding = self.require_move_byte_phase(&plan)?;
        self.check_move_public_parents(actor, &plan)?;
        let parent = self.open_directory(actor, &plan.source_root, &plan.source_parent)?;
        let leaf = plan.source.path.last().ok_or(FileError::StorageIntegrity)?;
        let source = Arc::new(Mutex::new(Some(parent.reopen_move_file_source(
            &OsString::from_wide(&leaf.name),
            plan.metadata.native(),
            plan.metadata.total_bytes,
        )?)));
        let private = self.open_private(&plan.destination_root)?;
        let file = private.open_staging(OsStr::new(&plan.stage_name))?;
        let stage = private.reopen_move_file_stage(
            OsStr::new(&plan.stage_name),
            file,
            binding.initial().into(),
            plan.metadata.native(),
            plan.metadata.total_bytes,
        )?;
        self.require_move_byte_phase(&plan)?;
        self.check_move_descriptor(actor, &plan, descriptor, Some(context))?;
        Ok((
            LocalFileMoveTransferSource::File(FileMoveTransferSource {
                manager: self.clone(),
                actor: actor.clone(),
                plan: plan.clone(),
                source: source.clone(),
            }),
            LocalFileMoveTransferSink::File(FileMoveTransferSink {
                manager: self.clone(),
                actor: actor.clone(),
                plan,
                source,
                stage: Some(stage),
                ready: None,
                verification: StageReadVerification::default(),
            }),
        ))
    }

    /// Query the original whole-move receipt without reopening either file.
    pub fn lookup_cross_volume_file_move_receipt(
        &self,
        actor: &TrustedFileActor,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, FileError> {
        self.check_transfer_context(actor, context)?;
        if directory::is_operation(self, actor, &descriptor.identity.idempotency_key)? {
            return directory::receipt(self, actor, descriptor, context);
        }
        let (_, plan) = self
            .store
            .cross_volume_plan(&actor.task_owner(), &descriptor.identity.idempotency_key)?;
        self.check_move_descriptor_identity(actor, &plan, descriptor, context)?;
        self.store.cross_volume_transfer_receipt(&plan)
    }

    pub(super) fn check_move_descriptor_identity(
        &self,
        actor: &TrustedFileActor,
        plan: &CrossVolumeMovePlan,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), FileError> {
        self.check_transfer_context(actor, context)?;
        if actor.task_owner() != plan.actor_binding
            || *descriptor != plan.descriptor
            || canonical_transfer_identity(&context.source_id, &context.actor, &plan.operation_id)
                .map_err(|_| FileError::InvalidRequest)?
                != descriptor.identity
        {
            return Err(FileError::Denied);
        }
        Ok(())
    }
}

impl FileMoveTransferSource {
    fn qualify(&self) -> Result<(), FileError> {
        self.manager
            .check_move_descriptor(&self.actor, &self.plan, &self.plan.descriptor, None)?;
        self.manager.require_move_byte_phase(&self.plan)?;
        self.manager
            .check_move_public_parents(&self.actor, &self.plan)?;
        self.source
            .lock()
            .map_err(|_| FileError::Unavailable)?
            .as_ref()
            .ok_or(FileError::EffectUncertain)?
            .verify_metadata(self.plan.metadata_digest)?;
        Ok(())
    }
}
impl TransferSource for FileMoveTransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.qualify().map_err(core_error)?;
        Ok(SourceSnapshot {
            object: self.plan.descriptor.source.clone(),
            total_bytes: self.plan.metadata.total_bytes,
        })
    }
    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.plan.descriptor.source {
            return Err(CoreError::Conflict);
        }
        if length > self.plan.descriptor.chunk_bytes {
            return Err(CoreError::LimitExceeded);
        }
        self.qualify().map_err(core_error)?;
        let bytes = self
            .source
            .lock()
            .map_err(|_| CoreError::SourceUnavailable)?
            .as_mut()
            .ok_or(CoreError::EffectUncertain)?
            .read_range(self.plan.metadata_digest, offset, length)
            .map_err(|error| core_error(error.into()))?;
        self.qualify().map_err(core_error)?;
        Ok(bytes)
    }
}

impl FileMoveTransferSink {
    fn read_stage_quantum(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<(Vec<u8>, StoredSnapshot, StoredSnapshot), CoreError> {
        if length > descriptor.chunk_bytes {
            return Err(CoreError::LimitExceeded);
        }
        let before = self
            .qualify_byte(descriptor, staging_id, None)
            .map_err(core_error)?;
        let bytes = self
            .stage
            .as_mut()
            .ok_or(CoreError::EffectUncertain)?
            .read_range(self.plan.metadata_digest, offset, length)
            .map_err(|error| core_error(error.into()))?;
        let after = self
            .qualify_byte(descriptor, staging_id, None)
            .map_err(core_error)?;
        Ok((bytes, before, after))
    }

    pub(super) fn qualify_byte(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        context: Option<&AuthenticatedTransferContext>,
    ) -> Result<StoredSnapshot, FileError> {
        if staging_id != self.plan.staging_id {
            return Err(FileError::Conflict);
        }
        self.manager
            .check_move_descriptor(&self.actor, &self.plan, descriptor, context)?;
        let binding = self.manager.require_move_byte_phase(&self.plan)?;
        self.manager
            .check_move_public_parents(&self.actor, &self.plan)?;
        self.source
            .lock()
            .map_err(|_| FileError::Unavailable)?
            .as_ref()
            .ok_or(FileError::EffectUncertain)?
            .verify_metadata(self.plan.metadata_digest)?;
        let actual: StoredSnapshot = self
            .stage
            .as_ref()
            .ok_or(FileError::EffectUncertain)?
            .snapshot()?
            .into();
        if actual.identity != binding.initial().identity
            || actual.creation_time != binding.initial().creation_time
        {
            return Err(FileError::Conflict);
        }
        Ok(actual)
    }
}
impl TransferSink for FileMoveTransferSink {
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        self.manager
            .check_move_descriptor_identity(&self.actor, &self.plan, descriptor, context)
            .map_err(core_error)?;
        Ok(self.manager.host.owner_person_id.clone())
    }
    fn qualify_current_write(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.qualify_byte(descriptor, staging_id, Some(context))
            .map(|_| ())
            .map_err(core_error)
    }
    fn qualify_resume(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.qualify_byte(descriptor, staging_id, Some(context))
            .map(|_| ())
            .map_err(core_error)
    }
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.verification.invalidate();
        if descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)? as usize
            != bytes.len()
        {
            return Err(CoreError::InvalidContract);
        }
        self.qualify_byte(descriptor, staging_id, None)
            .map_err(core_error)?;
        self.stage
            .as_mut()
            .ok_or(CoreError::EffectUncertain)?
            .write_range(self.plan.metadata_digest, offset, bytes)
            .map_err(|error| core_error(error.into()))?;
        self.qualify_byte(descriptor, staging_id, None)
            .map(|_| ())
            .map_err(core_error)
    }
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.verification.begin(offset).map_err(core_error)?;
        let (bytes, before, after) =
            self.read_stage_quantum(descriptor, staging_id, offset, length)?;
        self.verification
            .complete(offset, &bytes, &[(0, before, after)])
            .map_err(core_error)?;
        Ok(bytes)
    }
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        // Checkpoint disclosure can contain gaps; it is not final verification.
        self.verification.invalidate();
        self.read_stage_quantum(descriptor, staging_id, offset, length)
            .map(|(bytes, _, _)| bytes)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.manager
            .check_move_descriptor_identity(&self.actor, &self.plan, request.descriptor, context)
            .map_err(core_error)?;
        if request.staging_id != self.plan.staging_id {
            return Err(CoreError::Conflict);
        }
        let result = self.commit_move(request.descriptor, request.sha256, context, guard);
        let error = result.as_ref().err().copied();
        // Terminal jobs retain receipts, not strict filesystem capabilities.
        // Shared source ports cannot keep an Explorer-visible directory pinned.
        self.source
            .lock()
            .map_err(|_| CoreError::EffectUncertain)?
            .take();
        self.stage.take();
        self.ready.take();
        let terminal = self
            .manager
            .store
            .finish_cross_volume_move(&self.plan, &self.manager.host, context, error)
            .map_err(core_error)?;
        match terminal.effect.state {
            LocalFileEffectState::Applied => self
                .manager
                .store
                .cross_volume_transfer_receipt(&self.plan)
                .map_err(core_error)?
                .ok_or(CoreError::EffectUncertain),
            LocalFileEffectState::Partial => Err(CoreError::Conflict),
            LocalFileEffectState::Rejected => Err(core_error(error.unwrap_or(FileError::Conflict))),
            _ => Err(CoreError::EffectUncertain),
        }
    }
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.manager
            .lookup_cross_volume_file_move_receipt(&self.actor, descriptor, context)
            .map_err(core_error)
    }
}
