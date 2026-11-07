use super::*;

fn original_retired_source(
    plan: &DirectoryMovePlan,
    evidence: Option<&Value>,
) -> Result<bool, FileError> {
    let Some(evidence) = evidence else {
        return Ok(false);
    };
    let snapshot: StoredSnapshot = serde_json::from_value(evidence["actual"].clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    Ok(snapshot.directory
        && snapshot.identity == plan.source.snapshot.identity
        && snapshot.creation_time == plan.source.snapshot.creation_time
        && evidence["recycle_id"] == plan.recycle_id)
}

impl LocalFileManager {
    pub(super) fn check_tree_identity(
        &self,
        actor: &TrustedFileActor,
        plan: &DirectoryMovePlan,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), FileError> {
        self.check_transfer_context(actor, context)?;
        plan.digest()?;
        if plan.actor_binding != actor.task_owner()
            || descriptor != &plan.descriptor
            || canonical_transfer_identity(&context.source_id, &context.actor, &plan.operation_id)
                .map_err(|_| FileError::InvalidRequest)?
                != descriptor.identity
        {
            return Err(FileError::Denied);
        }
        Ok(())
    }

    pub(super) fn check_tree_current(
        &self,
        actor: &TrustedFileActor,
        plan: &DirectoryMovePlan,
        grants: bool,
    ) -> Result<scope::TreeCurrent, FileError> {
        if !grants {
            self.check_tree_roots(actor, plan)?;
            return Ok(scope::TreeCurrent::default());
        }
        let snapshot = self.authorization.action_snapshot(actor)?;
        self.check_tree_current_snapshot(actor, plan, snapshot.as_deref())
    }

    fn check_tree_roots(&self, actor: &TrustedFileActor, plan: &DirectoryMovePlan)
        -> Result<(), FileError> {
        self.check_actor(actor)?;
        plan.digest()?;
        if actor.task_owner() != plan.actor_binding {
            return Err(FileError::Denied);
        }
        for expected in [&plan.source_root, &plan.destination_root] {
            let current = self.root(&expected.root_id)?;
            if current.security_generation != expected.security_generation
                || current.definition_version != expected.definition_version
                || current.identity != expected.identity
                || current.private_control != expected.private_control
                || current.continuity != expected.continuity
                || current.source_kind != expected.source_kind
                || current.network != expected.network
                || current.host_path_utf16 != expected.host_path_utf16
                || current.trusted_source_utf16 != expected.trusted_source_utf16
                || self.root_is_quarantined(&current)?
            {
                return Err(FileError::StaleReference);
            }
        }
        Ok(())
    }

    fn check_tree_current_snapshot(&self, actor: &TrustedFileActor, plan: &DirectoryMovePlan,
        snapshot: Option<&dyn LocalFileActionSnapshot>) -> Result<scope::TreeCurrent, FileError> {
        self.check_tree_roots(actor, plan)?;
        for root in [&plan.source_root, &plan.destination_root] {
            self.check_published(actor, root)?;
        }
        if !actor.is_local_owner() {
            // Member effects always supply the snapshot held by their A1 S
            // lease. No helper in this branch reacquires the authorization port.
            return Ok(self.qualify_directory_move_scope(actor, &plan.source_root, &plan.source,
                &plan.destination_root, &plan.parent, &plan.operation_id,
                snapshot.ok_or(FileError::Unavailable)?)?.current);
        }
        let mut current = scope::TreeCurrent::default();
        for (root, entry) in [(&plan.source_root, &plan.source), (&plan.destination_root, &plan.parent)] {
            let target = self.target(root, entry);
            let stamp = self.authorize_in_snapshot(snapshot, actor, &target, ServerFileAction::MoveRename)?;
            current.checks.push((target, ServerFileAction::MoveRename, stamp));
        }
        Ok(current)
    }

    pub(super) fn recheck_tree_current(&self, actor: &TrustedFileActor, plan: &DirectoryMovePlan,
        previous: &scope::TreeCurrent) -> Result<(), FileError> {
        if self.check_tree_current(actor, plan, true)? != *previous {
            return Err(FileError::Conflict);
        }
        Ok(())
    }

    pub(super) fn open_tree_public(
        &self,
        actor: &TrustedFileActor,
        plan: &DirectoryMovePlan,
        root: &RootBinding,
        entry: &BoundEntry,
        bindings: bool,
    ) -> Result<NativeDirectory, FileError> {
        if entry.root_id != root.root_id || entry.generation != root.security_generation {
            return Err(FileError::StaleReference);
        }
        publications::check_root_publication(actor, root, entry)?;
        if bindings {
            self.check_directory_path_bindings(actor, entry)?;
        }
        let exclusions =
            self.private_exclusions_for_move(&plan.actor_binding, &plan.operation_id)?;
        let mut directory = self.open_root(root)?;
        for part in &entry.path {
            if root.private_control.as_ref().is_some_and(|private| {
                private.identity == part.identity || private.name_utf16 == part.name
            }) {
                return Err(FileError::Denied);
            }
            Self::assert_public_name(&exclusions, directory.snapshot()?.into(), &part.name)?;
            directory = directory.open_directory(&OsString::from_wide(&part.name))?;
            let actual: StoredSnapshot = directory.snapshot()?.into();
            Self::assert_public_entity(&exclusions, &actual)?;
            if actual.identity != part.identity || part.creation_time != Some(actual.creation_time)
            {
                return Err(FileError::StaleReference);
            }
        }
        Ok(directory)
    }

    pub(in crate::domain::cross_volume_move) fn prepare_cross_volume_directory_move(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        context: &AuthenticatedTransferContext,
        limits: FileTransferLimits,
        now: u64,
        claim: impl FnOnce(&UnifiedTransferDescriptor) -> Result<(), FileError>,
    ) -> Result<LocalFileMovePreparation, FileError> {
        self.check_transfer_context(actor, context)?;
        let LocalFileMutation::MoveRename {
            source_ref,
            expected_revision,
            parent_ref,
            name,
        } = &request.mutation
        else {
            return Err(FileError::InvalidRequest);
        };
        validate_operation(&request.operation_id)?;
        validate_new_name(name)?;
        let source = self.resolve(actor, source_ref, now)?;
        let parent = self.resolve(actor, parent_ref, now)?;
        if !source.snapshot.directory
            || source.path.is_empty()
            || !parent.snapshot.directory
            || object_revision(source.snapshot) != *expected_revision
        {
            return Err(FileError::Conflict);
        }
        self.refuse_private_directory_ancestor(&source)?;
        let source_root = self.root(&source.root_id)?;
        let destination_root = self.root(&parent.root_id)?;
        if source_root.network
            || destination_root.network
            || source_root.private_control.is_none()
            || destination_root.private_control.is_none()
            || source.snapshot.identity.volume() == parent.snapshot.identity.volume()
        {
            return Err(FileError::Unavailable);
        }
        self.check_published(actor, &source_root)?;
        self.check_published(actor, &destination_root)?;
        let snapshot = self.authorization.action_snapshot(actor)?;
        let qualified = if actor.is_local_owner() {
            for (root, entry) in [(&source_root, &source), (&destination_root, &parent)] {
                self.authorize_in_snapshot(snapshot.as_deref(), actor, &self.target(root, entry),
                    ServerFileAction::MoveRename)?;
            }
            None
        } else {
            Some(self.qualify_directory_move_scope(actor, &source_root, &source,
                &destination_root, &parent, &request.operation_id,
                snapshot.as_deref().ok_or(FileError::Unavailable)?)?)
        };
        let recheck_scope = || -> Result<(), FileError> {
            if let Some(previous) = &qualified {
                let current = self.authorization.action_snapshot(actor)?.ok_or(FileError::Unavailable)?;
                if self.qualify_directory_move_scope(actor, &source_root, &source,
                    &destination_root, &parent, &request.operation_id, &*current)?.current != previous.current
                {
                    return Err(FileError::Conflict);
                }
            }
            Ok(())
        };
        if let Some(scope) = &qualified {
            scope.prove_registered_routes(self, actor, &source_root)?;
            recheck_scope()?;
        }
        let source_native = self.open_directory(actor, &source_root, &source)?;
        if StoredSnapshot::from(source_native.snapshot()?) != source.snapshot {
            return Err(FileError::StaleReference);
        }
        let nodes = manifest::inventory(&source_native, limits.max_object_bytes)?;
        recheck_scope()?;
        if nodes[0].snapshot()? != source.snapshot {
            return Err(FileError::StaleReference);
        }
        let destination = self.open_directory(actor, &destination_root, &parent)?;
        match destination
            .metadata_batch(&[OsString::from(name)])?
            .pop()
            .ok_or(FileError::StorageIntegrity)?
        {
            Err(yichen_file_native::NativeError::NotFound) => (),
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(FileError::Conflict),
        }
        let mut source_parent = source.clone();
        source_parent.path.pop();
        source_parent.snapshot.directory = true;
        self.capture_directory_bindings(actor, &mut source_parent)?;
        let held_parent = self.open_directory(actor, &source_root, &source_parent)?;
        source_parent.snapshot = held_parent.snapshot()?.into();
        self.open_private(&source_root)?;
        self.open_private(&destination_root)?;
        drop(source_native);
        drop(destination);
        drop(held_parent);
        let request_digest = hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ));
        let staging_id = token()?;
        let empty = TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: staging_id.clone(),
            version: "pending".into(),
            binding_generation: parent.generation,
        };
        let mut plan = DirectoryMovePlan {
            version: 1,
            kind: "cross_volume_directory_move".into(),
            actor_binding: actor.task_owner(),
            operation_id: request.operation_id.clone(),
            request_digest: request_digest.clone(),
            source_root,
            source,
            source_parent,
            destination_root,
            parent,
            name: name.clone(),
            nodes,
            descriptor: UnifiedTransferDescriptor {
                identity: canonical_transfer_identity(
                    &context.source_id,
                    &context.actor,
                    &request.operation_id,
                )
                .map_err(|_| FileError::InvalidRequest)?,
                direction: TransferDirection::LocalCopy,
                source: empty.clone(),
                sink: empty,
                total_bytes: 0,
                chunk_bytes: limits.max_chunk_bytes,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                expected_sha256: None,
            },
            stage_name: format!("stage-{staging_id}"),
            staging_id,
            recycle_id: token()?,
            phases: Vec::new(),
            digest_cache: Arc::new(std::sync::OnceLock::new()),
        };
        plan.phases = manifest::phases(
            &plan.actor_binding,
            &plan.operation_id,
            &plan.request_digest,
            &plan.nodes,
        )?;
        plan.descriptor.source = plan.source_object()?;
        plan.descriptor.sink = plan.sink_object()?;
        plan.descriptor.total_bytes = plan.nodes.iter().map(TreeNode::length).sum();
        plan.validate()?;
        let current = self.check_tree_current(actor, &plan, true)?;
        claim(&plan.descriptor)?;
        let intent = self.store.prepare(&StoredIntent {
            actor_binding: plan.actor_binding.clone(),
            operation_id: plan.operation_id.clone(),
            request_digest,
            payload: json!({"cross_volume_directory_move":plan}),
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })?;
        if intent.receipt.is_some() || intent.state != LocalFileEffectState::Prepared {
            return Err(FileError::EffectUncertain);
        }
        self.store.reserve_tree_move(&intent, &plan, now)?;
        let sink = DirectoryMoveSink {
            manager: self.clone(),
            actor: actor.clone(),
            plan: plan.clone(),
            current: current.clone(),
            verification: StageReadVerification::default(),
        };
        sink.run_phase(0,None,context,None,Value::Null,|manager,actor,plan,admitted,tx|{
            let destination=manager.open_tree_public(actor,plan,&plan.destination_root,&plan.parent,true)?;
            let private=manager.open_private(&plan.destination_root)?;
            manager.store.start_tree_phase(admitted,plan,0)?;
            let (_directory,proof)=sink.native_result(private.create_move_directory_stage(&plan.stage_name,&destination),admitted,0)?;
            let evidence=json!({"snapshot":StoredSnapshot::from(proof.snapshot),"parent_dacl_sha256":proof.parent_dacl_sha256});
            let receipt=LocalFileEffectReceipt{operation_id:admitted.operation_id.clone(),state:LocalFileEffectState::Prepared,
                accepted_sequence:admitted.accepted_sequence,failure:None,entry:None,recycle_id:None};
            PostgresLocalFileStore::finish_tree_phase(tx,admitted,plan,0,&evidence,&receipt)?;
            Ok(evidence)
        })?;
        for ordinal in 1..plan.phases.len() {
            let phase = &plan.phases[ordinal];
            if !matches!(phase.role.as_str(), "prepare_dir" | "prepare_file") {
                continue;
            }
            sink.run_phase(ordinal,None,context,None,Value::Null,|manager,actor,plan,admitted,_tx|{
                let node=&plan.nodes[plan.phases[ordinal].node];
                if node.directory.is_some(){
                    let parent=sink.stage_directory(&node.relative[..node.relative.len()-1])?;
                    let name=String::from_utf16(node.relative.last().ok_or(FileError::StorageIntegrity)?).map_err(|_|FileError::StorageIntegrity)?;
                    manager.store.start_tree_phase(admitted,plan,ordinal)?;
                    let directory=sink.native_result(parent.create_directory(&name),admitted,ordinal)?;
                    Ok(json!({"snapshot":StoredSnapshot::from(directory.snapshot()?)}))
                }else{
                    let metadata=node.file.as_ref().ok_or(FileError::StorageIntegrity)?;
                    let private=manager.open_private(&plan.destination_root)?;
                    let name=sink.file_stage_name(plan.phases[ordinal].node);
                    manager.store.start_tree_phase(admitted,plan,ordinal)?;
                    let file=sink.native_result(private.create_staging(&name),admitted,ordinal)?;let initial:StoredSnapshot=file.snapshot()?.into();
                    let stage=private.prepare_move_file_stage(OsStr::new(&name),file,initial.into(),metadata.native(),metadata.total_bytes)?;
                    Ok(json!({"initial":initial,"actual":StoredSnapshot::from(stage.snapshot()?)}))
                }
            })?;
        }
        self.store.mark_tree_bytes_ready(&plan)?;
        let effect = self
            .store
            .load(&plan.actor_binding, &plan.operation_id)?
            .and_then(|intent| intent.receipt)
            .ok_or(FileError::EffectUncertain)?;
        Ok(LocalFileMovePreparation {
            effect,
            descriptor: plan.descriptor.clone(),
            staging_id: plan.staging_id.clone(),
            source: LocalFileMoveTransferSource::Directory(DirectoryMoveSource {
                manager: self.clone(),
                actor: actor.clone(),
                plan,
                current,
            }),
            sink: LocalFileMoveTransferSink::Directory(sink),
        })
    }
}

impl DirectoryMoveSink {
    pub(super) fn native_result<T>(
        &self,
        result: Result<T, yichen_file_native::NativeError>,
        intent: &StoredIntent,
        ordinal: usize,
    ) -> Result<T, FileError> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                if let Some(refusal) = native_refusal(error) {
                    self.manager
                        .store
                        .refuse_tree_phase(intent, &self.plan, ordinal, refusal)?;
                    Err(refusal)
                } else {
                    Err(FileError::EffectUncertain)
                }
            }
        }
    }
    fn phase_intent(
        &self,
        ordinal: usize,
        sha: Option<&str>,
        extra: Value,
    ) -> Result<StoredIntent, FileError> {
        if ordinal == 0 {
            let (intent, original) = self
                .manager
                .store
                .tree_move_plan(&self.plan.actor_binding, &self.plan.operation_id)?;
            if original != self.plan
                || intent.payload != json!({"cross_volume_directory_move":self.plan})
            {
                return Err(FileError::StorageIntegrity);
            }
            if intent.state != LocalFileEffectState::Prepared
                || intent.receipt.is_some()
                || intent.accepted_sequence.is_some()
            {
                return Err(FileError::EffectUncertain);
            }
            // The original intent predates its still-preparing tree reservation.
            // Only child phases create another intent through generic prepare.
            return Ok(intent);
        }
        let mut payload = json!({"move_operation":self.plan.operation_id,"move_phase":ordinal,"move_manifest_digest":self.plan.digest()?,
            "descriptor":self.plan.descriptor,"sha256":sha,"storage_owner":self.manager.host.owner_person_id});
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                payload[key] = value
            }
        }
        self.manager.store.prepare(&StoredIntent {
            actor_binding: self.plan.actor_binding.clone(),
            operation_id: self.plan.phases[ordinal].operation.clone(),
            request_digest: hex(&Sha256::digest(
                serde_json::to_vec(&payload).map_err(|_| FileError::StorageIntegrity)?,
            )),
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })
    }
    pub(super) fn run_phase(
        &self,
        ordinal: usize,
        sha: Option<&str>,
        context: &AuthenticatedTransferContext,
        guard: Option<&dyn AuthorizationGuard>,
        extra: Value,
        mut native: impl FnMut(
            &LocalFileManager,
            &TrustedFileActor,
            &DirectoryMovePlan,
            &StoredIntent,
            &mut Transaction<'_>,
        ) -> Result<Value, FileError>,
    ) -> Result<Value, FileError> {
        let manager = &self.manager;
        let plan = &self.plan;
        let compensation = matches!(
            plan.phases[ordinal].role.as_str(),
            "post_manifest" | "restore"
        );
        if let Some(record) = manager.store.tree_phase(plan, ordinal)? {
            if ordinal == 0 && record.intent.request_digest != plan.request_digest {
                return Err(FileError::StorageIntegrity);
            }
            if ordinal == 0 && record.phase == "destination_applied" || record.applied() {
                return record.evidence.ok_or(FileError::StorageIntegrity);
            }
            if record.intent.receipt.is_some() {
                return Err(crate::storage::failure_error(
                    record
                        .intent
                        .receipt
                        .and_then(|receipt| receipt.failure)
                        .ok_or(FileError::StorageIntegrity)?,
                ));
            }
            if record.intent.state != LocalFileEffectState::Prepared
                || record.intent.accepted_sequence.is_some()
            {
                return Err(FileError::EffectUncertain);
            }
        }
        let intent = self.phase_intent(ordinal, sha, extra)?;
        let mut output = None;
        let result = manager.with_ordered_file_effect(&self.actor, &intent, |admitted| {
            let point = if compensation {
                AuthorizationPoint::RecoverReceipt
            } else {
                AuthorizationPoint::Commit
            };
            if let Some(guard) = guard {
                guard
                    .authorize(context, &plan.descriptor, point)
                    .map_err(file_error_from_core)?
            }
            manager.check_tree_identity(&self.actor, plan, &plan.descriptor, context)?;
            let current = if compensation {
                manager.check_tree_current(&self.actor, plan, false)?
            } else {
                self.check_current()?
            };
            if compensation
                && !original_retired_source(
                    plan,
                    manager
                        .store
                        .tree_applied(plan, plan.role("source", 0)?)?
                        .as_ref(),
                )?
            {
                return Err(FileError::EffectUncertain);
            }
            let mut effect = |snapshot: Option<&dyn LocalFileActionSnapshot>| {
                manager.store.with_effect_transaction(|tx| {
                    let mut roots = [
                        plan.source_root.root_id.as_str(),
                        plan.destination_root.root_id.as_str(),
                    ];
                    roots.sort_unstable();
                    root_lock(tx, roots[0])?;
                    if roots[0] != roots[1] {
                        root_lock(tx, roots[1])?
                    }
                    let _effect = manager.effect.lock().map_err(|_| FileError::Unavailable)?;
                    if let Some(snapshot) = snapshot {
                        if manager.check_tree_current_snapshot(&self.actor, plan, Some(snapshot))? != current {
                            return Err(FileError::Conflict);
                        }
                    } else {
                        manager.check_tree_roots(&self.actor, plan)?;
                    }
                    if plan.phases[ordinal].role == "post_manifest" {
                        manager.store.start_tree_phase(admitted, plan, ordinal)?
                    }
                    let evidence = native(manager, &self.actor, plan, admitted, tx)?;
                    if ordinal == 0 {
                        output = Some(evidence);
                        return Ok(LocalFileEffectReceipt {
                            operation_id: admitted.operation_id.clone(),
                            state: LocalFileEffectState::Prepared,
                            accepted_sequence: admitted.accepted_sequence,
                            failure: None,
                            entry: None,
                            recycle_id: None,
                        });
                    }
                    let failure = evidence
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
                        recycle_id: (plan.phases[ordinal].role == "source" && failure.is_none())
                            .then(|| plan.recycle_id.clone()),
                    };
                    PostgresLocalFileStore::finish_tree_phase(
                        tx, admitted, plan, ordinal, &evidence, &receipt,
                    )?;
                    output = Some(evidence);
                    Ok(receipt)
                })
            };
            if compensation {
                effect(None)
            } else if self.actor.is_local_owner() {
                manager.authorization.fenced_effect(&self.actor, &current.checks,
                    &mut || effect(None))
            } else {
                let source = current.checks.first().ok_or(FileError::StorageIntegrity)?;
                let parent = current.checks.get(1).ok_or(FileError::StorageIntegrity)?;
                manager.authorization.fenced_directory_move(&self.actor, &source.0,
                    &parent.0, source.2, &mut |snapshot| effect(Some(snapshot)))
            }
        });
        match result {
            Ok(receipt)
                if matches!(
                    receipt.state,
                    LocalFileEffectState::Prepared | LocalFileEffectState::Applied
                ) =>
            {
                output.ok_or(FileError::EffectUncertain)
            }
            Ok(receipt) => Err(crate::storage::failure_error(
                receipt.failure.ok_or(FileError::StorageIntegrity)?,
            )),
            Err(error) => {
                if let Some(evidence) = manager.store.tree_applied(plan, ordinal)? {
                    Ok(evidence)
                } else {
                    Err(error)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compensation_needs_this_retired_whole_source_not_a_manifest_or_another_receipt() {
        let plan = super::super::tests::plan();
        assert!(!original_retired_source(&plan, None).unwrap());
        let evidence = json!({"actual":plan.source.snapshot,"recycle_id":plan.recycle_id});
        assert!(original_retired_source(&plan, Some(&evidence)).unwrap());
        let mut other = evidence.clone();
        other["recycle_id"] = "other-op-recycle".into();
        assert!(!original_retired_source(&plan, Some(&other)).unwrap());
        let mut snapshot = plan.source.snapshot;
        snapshot.creation_time += 1;
        other = json!({"actual":snapshot,"recycle_id":plan.recycle_id});
        assert!(!original_retired_source(&plan, Some(&other)).unwrap());
        snapshot = plan.source.snapshot;
        snapshot.identity = plan.destination_root.identity;
        other = json!({"actual":snapshot,"recycle_id":plan.recycle_id});
        assert!(!original_retired_source(&plan, Some(&other)).unwrap());
    }
}
