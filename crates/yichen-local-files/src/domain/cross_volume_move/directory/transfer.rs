use super::*;

fn segments(
    plan: &DirectoryMovePlan,
    offset: u64,
    length: usize,
) -> Result<Vec<(usize, u64, usize)>, FileError> {
    if length > plan.descriptor.chunk_bytes as usize
        || offset
            .checked_add(length as u64)
            .is_none_or(|end| end > plan.descriptor.total_bytes)
    {
        return Err(FileError::LimitExceeded);
    }
    let mut result = Vec::new();
    let mut next = offset;
    let mut remaining = length;
    // Validated immutable aggregate offsets are monotone, including empty
    // files/directories. Find only this quantum's span, not the whole tree.
    let start = plan
        .nodes
        .partition_point(|node| node.offset + node.length() <= offset);
    for (index, node) in plan.nodes.iter().enumerate().skip(start) {
        if remaining == 0 {
            break;
        }
        if node.file.is_none() || next >= node.offset + node.length() {
            continue;
        }
        if next < node.offset {
            return Err(FileError::StorageIntegrity);
        }
        let take = (node.offset + node.length() - next).min(remaining as u64) as usize;
        result.push((index, next - node.offset, take));
        next += take as u64;
        remaining -= take;
    }
    if remaining != 0 {
        return Err(FileError::StorageIntegrity);
    }
    Ok(result)
}

impl LocalFileManager {
    pub(super) fn tree_byte_phase(&self, plan: &DirectoryMovePlan) -> Result<(), FileError> {
        self.store.check_tree_bytes_ready(plan)
    }
}
impl DirectoryMoveSink {
    pub(super) fn check_current(&self) -> Result<scope::TreeCurrent, FileError> {
        let current = self.manager.check_tree_current(&self.actor, &self.plan, true)?;
        if current != self.current { return Err(FileError::Conflict); }
        Ok(current)
    }
    pub(super) fn file_stage_name(&self, index: usize) -> String {
        format!("{}-f-{index}", self.plan.stage_name)
    }
    pub(super) fn stage_root(&self) -> Result<NativeDirectory, FileError> {
        let original = self
            .manager
            .store
            .tree_phase(&self.plan, 0)?
            .and_then(|record| record.evidence)
            .ok_or(FileError::EffectUncertain)?;
        let metadata = self
            .manager
            .store
            .tree_applied(&self.plan, self.plan.role("metadata_dir", 0)?)?;
        let snapshot: StoredSnapshot =
            serde_json::from_value(metadata.as_ref().unwrap_or(&original)["snapshot"].clone())
                .map_err(|_| FileError::StorageIntegrity)?;
        Ok(self
            .manager
            .open_private(&self.plan.destination_root)?
            .open_move_directory_stage(OsStr::new(&self.plan.stage_name), snapshot.into())?)
    }
    pub(super) fn stage_directory(
        &self,
        relative: &[Vec<u16>],
    ) -> Result<NativeDirectory, FileError> {
        let mut held = self.stage_root()?;
        for depth in 0..relative.len() {
            let index = self
                .plan
                .nodes
                .iter()
                .position(|node| node.directory.is_some() && node.relative == relative[..=depth])
                .ok_or(FileError::StorageIntegrity)?;
            let metadata = self
                .manager
                .store
                .tree_applied(&self.plan, self.plan.role("metadata_dir", index)?)?;
            let known = match metadata {
                Some(value) => value,
                None => self
                    .manager
                    .store
                    .tree_applied(&self.plan, self.plan.role("prepare_dir", index)?)?
                    .ok_or(FileError::EffectUncertain)?,
            };
            let expected: StoredSnapshot = serde_json::from_value(known["snapshot"].clone())
                .map_err(|_| FileError::StorageIntegrity)?;
            held = held.open_directory(&OsString::from_wide(&relative[depth]))?;
            let actual: StoredSnapshot = held.snapshot()?.into();
            if actual.identity != expected.identity
                || actual.creation_time != expected.creation_time
            {
                return Err(FileError::Conflict);
            }
        }
        Ok(held)
    }
    pub(super) fn stage(&self, index: usize) -> Result<MoveFileStage, FileError> {
        let metadata = self.plan.nodes[index]
            .file
            .as_ref()
            .ok_or(FileError::StorageIntegrity)?;
        let evidence = self
            .manager
            .store
            .tree_applied(&self.plan, self.plan.role("prepare_file", index)?)?
            .ok_or(FileError::EffectUncertain)?;
        let initial: StoredSnapshot = serde_json::from_value(evidence["initial"].clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        let private = self.manager.open_private(&self.plan.destination_root)?;
        let name = self.file_stage_name(index);
        let file = private.open_staging(OsStr::new(&name))?;
        Ok(private.reopen_move_file_stage(
            OsStr::new(&name),
            file,
            initial.into(),
            metadata.native(),
            metadata.total_bytes,
        )?)
    }
    pub(super) fn qualify(
        &self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        c: Option<&AuthenticatedTransferContext>,
    ) -> Result<scope::TreeCurrent, FileError> {
        if d != &self.plan.descriptor || id != self.plan.staging_id {
            return Err(FileError::Conflict);
        }
        if let Some(c) = c {
            self.manager
                .check_tree_identity(&self.actor, &self.plan, d, c)?
        }
        let current = self.check_current()?;
        self.manager.tree_byte_phase(&self.plan)?;
        Ok(current)
    }
}
impl DirectoryMoveSource {
    fn qualify_read(&self) -> Result<scope::TreeCurrent, FileError> {
        let current = self.manager.check_tree_current(&self.actor, &self.plan, true)?;
        if current != self.current { return Err(FileError::Conflict); }
        self.manager.tree_byte_phase(&self.plan)?;
        Ok(current)
    }
}
impl TransferSource for DirectoryMoveSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.qualify_read().map_err(core_error)?;
        Ok(SourceSnapshot {
            object: self.plan.descriptor.source.clone(),
            total_bytes: self.plan.descriptor.total_bytes,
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
        let current = self.qualify_read().map_err(core_error)?;
        let spans = segments(&self.plan, offset, length as usize).map_err(core_error)?;
        let root = self
            .manager
            .open_tree_public(
                &self.actor,
                &self.plan,
                &self.plan.source_root,
                &self.plan.source,
                true,
            )
            .map_err(core_error)?;
        let mut bytes = Vec::with_capacity(length as usize);
        for (index, offset, length) in spans {
            let node = &self.plan.nodes[index];
            let metadata = node.file.as_ref().ok_or(CoreError::InvalidState)?;
            let parent = manifest::open_relative(&root, &node.relative[..node.relative.len() - 1])
                .map_err(core_error)?;
            let mut source = parent
                .reopen_move_file_source(
                    &OsString::from_wide(node.relative.last().ok_or(CoreError::InvalidState)?),
                    metadata.native(),
                    metadata.total_bytes,
                )
                .map_err(|error| core_error(error.into()))?;
            bytes.extend(
                source
                    .read_range(
                        metadata
                            .native()
                            .digest()
                            .map_err(|error| core_error(error.into()))?,
                        offset,
                        length as u32,
                    )
                    .map_err(|error| core_error(error.into()))?,
            );
        }
        self.manager.recheck_tree_current(&self.actor, &self.plan, &current).map_err(core_error)?;
        self.manager.tree_byte_phase(&self.plan).map_err(core_error)?;
        Ok(bytes)
    }
}
impl TransferSink for DirectoryMoveSink {
    fn expected_storage_owner(
        &self,
        d: &UnifiedTransferDescriptor,
        c: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        self.manager
            .check_tree_identity(&self.actor, &self.plan, d, c)
            .map_err(core_error)?;
        Ok(self.manager.host.owner_person_id.clone())
    }
    fn qualify_current_write(
        &self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        c: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.qualify(d, id, Some(c)).map(|_| ()).map_err(core_error)
    }
    fn qualify_resume(
        &self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        c: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.qualify(d, id, Some(c)).map(|_| ()).map_err(core_error)
    }
    fn write_chunk(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.verification.invalidate();
        if d.chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)? as usize
            != bytes.len()
        {
            return Err(CoreError::InvalidContract);
        }
        let current = self.qualify(d, id, None).map_err(core_error)?;
        let mut copied = 0;
        for (index, offset, length) in
            segments(&self.plan, offset, bytes.len()).map_err(core_error)?
        {
            let metadata = self.plan.nodes[index]
                .file
                .as_ref()
                .ok_or(CoreError::InvalidState)?;
            self.stage(index)
                .map_err(core_error)?
                .write_range(
                    metadata
                        .native()
                        .digest()
                        .map_err(|error| core_error(error.into()))?,
                    offset,
                    &bytes[copied..copied + length],
                )
                .map_err(|error| core_error(error.into()))?;
            copied += length;
        }
        self.manager.recheck_tree_current(&self.actor, &self.plan, &current).map_err(core_error)?;
        self.manager.tree_byte_phase(&self.plan).map_err(core_error)
    }
    fn read_chunk(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.verification.begin(offset).map_err(core_error)?;
        let (bytes, versions) = self.read_stage_quantum(d, id, offset, length)?;
        self.verification
            .complete(offset, &bytes, &versions)
            .map_err(core_error)?;
        Ok(bytes)
    }
    fn read_resume_chunk(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.verification.invalidate();
        self.read_stage_quantum(d, id, offset, length)
            .map(|(bytes, _)| bytes)
    }
    fn commit(
        &mut self,
        r: CommitRequest<'_>,
        c: &AuthenticatedTransferContext,
        g: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.manager
            .check_tree_identity(&self.actor, &self.plan, r.descriptor, c)
            .map_err(core_error)?;
        if r.staging_id != self.plan.staging_id {
            return Err(CoreError::Conflict);
        }
        let result = self.commit_tree(r.sha256, c, g);
        let error = result.err();
        let outcome = self
            .manager
            .store
            .finish_tree_move(&self.plan, &self.manager.host, c, error)
            .map_err(core_error)?;
        match outcome.effect.state {
            LocalFileEffectState::Applied => self
                .manager
                .store
                .tree_transfer_receipt(&self.plan)
                .map_err(core_error)?
                .ok_or(CoreError::EffectUncertain),
            LocalFileEffectState::Partial | LocalFileEffectState::Rejected => {
                Err(core_error(error.unwrap_or(FileError::Conflict)))
            }
            _ => Err(CoreError::EffectUncertain),
        }
    }
    fn lookup_receipt(
        &mut self,
        d: &UnifiedTransferDescriptor,
        c: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.manager
            .check_tree_identity(&self.actor, &self.plan, d, c)
            .map_err(core_error)?;
        self.manager
            .store
            .tree_transfer_receipt(&self.plan)
            .map_err(core_error)
    }
}

impl DirectoryMoveSink {
    fn read_stage_quantum(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        length: u32,
    ) -> Result<(Vec<u8>, Vec<(usize, StoredSnapshot, StoredSnapshot)>), CoreError> {
        if length > d.chunk_bytes {
            return Err(CoreError::LimitExceeded);
        }
        let current = self.qualify(d, id, None).map_err(core_error)?;
        let mut bytes = Vec::with_capacity(length as usize);
        let mut versions = Vec::new();
        for (index, offset, length) in
            segments(&self.plan, offset, length as usize).map_err(core_error)?
        {
            let metadata = self.plan.nodes[index]
                .file
                .as_ref()
                .ok_or(CoreError::InvalidState)?;
            let mut stage = self.stage(index).map_err(core_error)?;
            let before: StoredSnapshot = stage
                .snapshot()
                .map_err(|error| core_error(error.into()))?
                .into();
            bytes.extend(
                stage
                    .read_range(
                        metadata
                            .native()
                            .digest()
                            .map_err(|error| core_error(error.into()))?,
                        offset,
                        length as u32,
                    )
                    .map_err(|error| core_error(error.into()))?,
            );
            let after: StoredSnapshot = stage
                .snapshot()
                .map_err(|error| core_error(error.into()))?
                .into();
            versions.push((index, before, after));
        }
        self.manager.recheck_tree_current(&self.actor, &self.plan, &current).map_err(core_error)?;
        self.manager.tree_byte_phase(&self.plan).map_err(core_error)?;
        Ok((bytes, versions))
    }
}

pub(in crate::domain::cross_volume_move) fn is_operation(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    operation: &str,
) -> Result<bool, FileError> {
    Ok(manager
        .store
        .load(&actor.task_owner(), operation)?
        .is_some_and(|intent| intent.payload.get("cross_volume_directory_move").is_some()))
}
pub(in crate::domain::cross_volume_move) fn authorize(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    d: &UnifiedTransferDescriptor,
    c: &AuthenticatedTransferContext,
    p: AuthorizationPoint,
) -> Result<(), FileError> {
    let (_, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &d.identity.idempotency_key)?;
    manager.check_tree_identity(actor, &plan, d, c)?;
    manager.store.tree_prepared_link(&plan)?;
    if p != AuthorizationPoint::RecoverReceipt {
        manager.check_tree_current(actor, &plan, true)?;
    }
    Ok(())
}
pub(in crate::domain::cross_volume_move) fn validate_task(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    c: &AuthenticatedTransferContext,
    task: &yichen_transfer::CanonicalTransferTask,
) -> Result<(), FileError> {
    let (_, plan) = manager.store.tree_move_plan(
        &actor.task_owner(),
        &task.descriptor.identity.idempotency_key,
    )?;
    manager.check_tree_identity(actor, &plan, &task.descriptor, c)?;
    let visibility = if actor.is_local_owner() {
        yichen_transfer::TaskVisibility::Private
    } else {
        yichen_transfer::TaskVisibility::Shared
    };
    if task.actor != c.actor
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
    manager.store.tree_prepared_link(&plan)?;
    Ok(())
}
pub(in crate::domain::cross_volume_move) fn preparation(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    request: &LocalFileMutationRequest,
    c: &AuthenticatedTransferContext,
) -> Result<Option<LocalFileMovePreparationFacts>, FileError> {
    let (intent, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &request.operation_id)?;
    if plan.request_digest
        != hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ))
    {
        return Err(FileError::Conflict);
    }
    manager.check_tree_identity(actor, &plan, &plan.descriptor, c)?;
    manager.check_tree_current(actor, &plan, true)?;
    manager.tree_byte_phase(&plan)?;
    Ok(Some(LocalFileMovePreparationFacts {
        effect: intent.receipt.ok_or(FileError::EffectUncertain)?,
        descriptor: plan.descriptor,
        staging_id: plan.staging_id,
    }))
}
pub(in crate::domain::cross_volume_move) fn resume(
    manager: &Arc<LocalFileManager>,
    actor: &TrustedFileActor,
    d: &UnifiedTransferDescriptor,
    id: &str,
    c: &AuthenticatedTransferContext,
) -> Result<(LocalFileMoveTransferSource, LocalFileMoveTransferSink), FileError> {
    let (_, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &d.identity.idempotency_key)?;
    manager.check_tree_identity(actor, &plan, d, c)?;
    let current = manager.check_tree_current(actor, &plan, true)?;
    manager.tree_byte_phase(&plan)?;
    if id != plan.staging_id {
        return Err(FileError::Conflict);
    }
    Ok((
        LocalFileMoveTransferSource::Directory(DirectoryMoveSource {
            manager: manager.clone(),
            actor: actor.clone(),
            plan: plan.clone(),
            current: current.clone(),
        }),
        LocalFileMoveTransferSink::Directory(DirectoryMoveSink {
            manager: manager.clone(),
            actor: actor.clone(),
            plan,
            current,
            verification: StageReadVerification::default(),
        }),
    ))
}
pub(in crate::domain::cross_volume_move) fn qualify_resume(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    c: &AuthenticatedTransferContext,
    task: &yichen_transfer::CanonicalTransferTask,
) -> Result<(), FileError> {
    validate_task(manager, actor, c, task)?;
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
    let (_, plan) = manager.store.tree_move_plan(
        &actor.task_owner(),
        &task.descriptor.identity.idempotency_key,
    )?;
    manager.check_tree_current(actor, &plan, true)?;
    manager.tree_byte_phase(&plan)
}
pub(in crate::domain::cross_volume_move) fn result(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    d: &UnifiedTransferDescriptor,
    c: &AuthenticatedTransferContext,
) -> Result<LocalFileMoveResult, FileError> {
    let (_, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &d.identity.idempotency_key)?;
    manager.check_tree_identity(actor, &plan, d, c)?;
    manager.store.tree_result(&plan)
}
pub(in crate::domain::cross_volume_move) fn settle(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    d: &UnifiedTransferDescriptor,
    c: &AuthenticatedTransferContext,
    error: Option<FileError>,
) -> Result<LocalFileMoveResult, FileError> {
    let (_, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &d.identity.idempotency_key)?;
    manager.check_tree_identity(actor, &plan, d, c)?;
    manager
        .store
        .finish_tree_move(&plan, &manager.host, c, error)
}
pub(in crate::domain::cross_volume_move) fn receipt(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    d: &UnifiedTransferDescriptor,
    c: &AuthenticatedTransferContext,
) -> Result<Option<TransferCommitReceipt>, FileError> {
    let (_, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &d.identity.idempotency_key)?;
    manager.check_tree_identity(actor, &plan, d, c)?;
    manager.store.tree_transfer_receipt(&plan)
}
pub(in crate::domain::cross_volume_move) fn known_failure(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    c: &AuthenticatedTransferContext,
    task: &yichen_transfer::CanonicalTransferTask,
) -> Result<(), FileError> {
    validate_task(manager, actor, c, task)?;
    let (_, plan) = manager.store.tree_move_plan(
        &actor.task_owner(),
        &task.descriptor.identity.idempotency_key,
    )?;
    manager.store.tree_known_failure(&plan, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aggregate_quantum_crosses_files_and_ads_without_a_second_task_or_empty_file_hole() {
        let mut plan = super::super::tests::plan();
        let mut tail = plan.nodes[2].clone();
        tail.relative = vec!["tail.bin".encode_utf16().collect()];
        let file = tail.file.as_mut().unwrap();
        file.source.length = 2;
        file.streams[0].length = 2;
        file.total_bytes = 2;
        plan.nodes.push(tail);
        plan.descriptor.total_bytes = 7;
        assert_eq!(segments(&plan, 3, 4).unwrap(), vec![(1, 3, 2), (3, 0, 2)]);
        assert!(segments(&plan, 7, 0).unwrap().is_empty());
        assert_eq!(segments(&plan, 7, 1), Err(FileError::LimitExceeded));
        assert_eq!(segments(&plan, u64::MAX, 1), Err(FileError::LimitExceeded));
        assert_eq!(segments(&plan, 0, 5), Err(FileError::LimitExceeded));
    }
}
