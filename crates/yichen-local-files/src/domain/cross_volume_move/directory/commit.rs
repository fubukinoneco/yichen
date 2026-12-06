use super::*;

fn file_copy_matches(
    original: &StoredMoveMetadata,
    current: &StoredMoveMetadata,
    source: bool,
) -> bool {
    let left = original.source;
    let right = current.source;
    (!source || left.identity == right.identity && left.change_time == right.change_time)
        && left.directory == right.directory
        && left.creation_time == right.creation_time
        && left.length == right.length
        && left.last_write_time == right.last_write_time
        && left.attributes == right.attributes
        && original.streams == current.streams
        && original.extended_attributes == current.extended_attributes
        && original.total_bytes == current.total_bytes
}

impl DirectoryMoveSink {
    pub(super) fn commit_tree(
        &self,
        sha: &str,
        c: &AuthenticatedTransferContext,
        g: &dyn AuthorizationGuard,
    ) -> Result<(), FileError> {
        validate_transfer_sha256(sha).map_err(|_| FileError::InvalidRequest)?;
        if self
            .manager
            .store
            .tree_transfer_receipt(&self.plan)?
            .is_some()
        {
            return Ok(());
        }
        self.check_current()?;
        self.verification
            .require_complete(self.plan.descriptor.total_bytes, sha)?;
        // Every stream has passed the original aggregate core SHA before any
        // publication. These finite phases still target the hidden new tree.
        for (ordinal, phase) in self.plan.phases.iter().enumerate() {
            match phase.role.as_str() {
                "metadata_file" => {
                    self.run_phase(ordinal,Some(sha),c,Some(g),Value::Null,|manager,_actor,plan,admitted,_tx|{
                    let metadata=plan.nodes[phase.node].file.as_ref().ok_or(FileError::StorageIntegrity)?;
                    let stage=self.stage(phase.node)?;
                    self.verification.require_current(phase.node, metadata.total_bytes, stage.snapshot()?.into())?;
                    manager.store.start_tree_phase(admitted,plan,ordinal)?;
                    let ready=self.native_result(stage.apply_metadata(metadata.native().digest()?),admitted,ordinal)?;
                    Ok(json!({"metadata_proof":StoredMetadataProof::from(ready.metadata_proof()?),"sha256":sha}))
                })?;
                }
                "copy_file" => {
                    self.run_phase(ordinal,Some(sha),c,Some(g),Value::Null,|manager,_actor,plan,admitted,_tx|{
                    let node=&plan.nodes[phase.node];let metadata=node.file.as_ref().ok_or(FileError::StorageIntegrity)?;
                    let evidence=manager.store.tree_applied(plan,plan.role("metadata_file",phase.node)?)?.ok_or(FileError::EffectUncertain)?;
                    let proof:StoredMetadataProof=serde_json::from_value(evidence["metadata_proof"].clone()).map_err(|_|FileError::StorageIntegrity)?;
                    let private=manager.open_private(&plan.destination_root)?;
                    let ready=private.reopen_move_file_publication_ready(OsStr::new(&self.file_stage_name(phase.node)),proof.native(),metadata.native(),metadata.total_bytes)?;
                    let parent=self.stage_directory(&node.relative[..node.relative.len()-1])?;
                    let name=String::from_utf16(node.relative.last().ok_or(FileError::StorageIntegrity)?).map_err(|_|FileError::StorageIntegrity)?;
                    manager.store.start_tree_phase(admitted,plan,ordinal)?;
                    let publication=self.native_result(ready.publish(&parent,&name,metadata.native().digest()?),admitted,ordinal)?;
                    Ok(json!({"actual":StoredSnapshot::from(publication.publication.snapshot),"dacl_sha256":publication.publication.dacl_sha256,
                        "parent_dacl_sha256":publication.publication.parent_dacl_sha256,"metadata_matched":publication.metadata_check==MoveFileMetadataCheck::Matched,"sha256":sha}))
                })?;
                }
                "metadata_dir" => {
                    self.run_phase(
                        ordinal,
                        Some(sha),
                        c,
                        Some(g),
                        Value::Null,
                        |manager, _actor, plan, admitted, _tx| {
                            let node = &plan.nodes[phase.node];
                            let directory = self.stage_directory(&node.relative)?;
                            let current = directory.snapshot()?;
                            manager.store.start_tree_phase(admitted, plan, ordinal)?;
                            let snapshot = self.native_result(
                                directory.apply_move_directory_metadata(
                                    current,
                                    &node
                                        .directory
                                        .as_ref()
                                        .ok_or(FileError::StorageIntegrity)?
                                        .native(),
                                ),
                                admitted,
                                ordinal,
                            )?;
                            Ok(json!({"snapshot":StoredSnapshot::from(snapshot),"sha256":sha}))
                        },
                    )?;
                }
                _ => (),
            }
        }
        // Core readback already hashed these stages. Every metadata phase
        // fences that exact verified version. Bind copies to original receipts
        // instead of rehashing the hidden tree. The private ancestor proves
        // provenance independently of the new tree's normal Windows ACL.
        self.check_current()?;
        let stage = self.stage_root()?;
        if !self.verify_tree(&stage, false, sha, c, g, AuthorizationPoint::Commit, false)? {
            return Err(FileError::Conflict);
        }
        let expected: StoredSnapshot = stage.snapshot()?.into();
        drop(stage);
        let prepare = self
            .manager
            .store
            .tree_phase(&self.plan, 0)?
            .and_then(|record| record.evidence)
            .ok_or(FileError::EffectUncertain)?;
        let parent_dacl: [u8; 32] = serde_json::from_value(prepare["parent_dacl_sha256"].clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        let destination_ordinal = self.plan.role("destination", 0)?;
        self.run_phase(destination_ordinal,Some(sha),c,Some(g),Value::Null,|manager,actor,plan,admitted,_tx|{
            let parent=manager.open_tree_public(actor,plan,&plan.destination_root,&plan.parent,true)?;
            let private=manager.open_private(&plan.destination_root)?;
            manager.store.start_tree_phase(admitted,plan,destination_ordinal)?;
            let actual=self.native_result(private.publish_move_directory_stage(OsStr::new(&plan.stage_name),expected.into(),&parent,&plan.name,parent_dacl),admitted,destination_ordinal)?;
            Ok(json!({"actual":StoredSnapshot::from(actual),"parent_dacl_sha256":parent_dacl,"sha256":sha}))
        })?;
        self.check_current()?;
        let source_parent = self.manager.open_tree_public(
            &self.actor,
            &self.plan,
            &self.plan.source_root,
            &self.plan.source_parent,
            true,
        )?;
        let source_name = OsString::from_wide(
            &self
                .plan
                .source
                .path
                .last()
                .ok_or(FileError::StorageIntegrity)?
                .name,
        );
        let current: StoredSnapshot = source_parent
            .metadata_batch(&[source_name])?
            .pop()
            .ok_or(FileError::StorageIntegrity)??
            .into();
        if current.identity != self.plan.source.snapshot.identity
            || current.creation_time != self.plan.source.snapshot.creation_time
            || !current.directory
        {
            return Err(FileError::StaleReference);
        }
        let mut source = self.plan.source.clone();
        source.snapshot = current;
        let mut parent = self.plan.source_parent.clone();
        parent.snapshot = source_parent.snapshot()?.into();
        drop(source_parent);
        let source_ordinal = self.plan.role("source", 0)?;
        self.run_phase(source_ordinal,Some(sha),c,Some(g),json!({"action":ServerFileAction::MoveRename,"source":source}),|manager,actor,plan,admitted,tx|{
            let parent_native=manager.open_tree_public(actor,plan,&plan.source_root,&parent,true)?;
            let native_name=OsString::from_wide(&source.path.last().ok_or(FileError::StorageIntegrity)?.name);
            let actual:StoredSnapshot=parent_native.metadata_batch(&[native_name.clone()])?.pop().ok_or(FileError::StorageIntegrity)??.into();
            if actual!=source.snapshot{return Err(FileError::Conflict)}
            let(private,catalog)=manager.begin_move_recycle(admitted,&plan.source_root,&source,&parent,&plan.recycle_id)?;
            manager.store.start_tree_phase(admitted,plan,source_ordinal)?;
            match private.receive_directory(&parent_native,&native_name,actual.into(),&plan.recycle_id){
                Ok(recycled)=>{
                    PostgresLocalFileStore::finish_move_recycle(tx,admitted,&catalog,Some(recycled.into()),unix_ms_now())?;
                    Ok(json!({"actual":StoredSnapshot::from(recycled),"recycle_id":plan.recycle_id,"directory_recycle":catalog.evidence()?,"sha256":sha}))
                }
                Err(error)=>{if let Some(refusal)=native_refusal(error){
                    PostgresLocalFileStore::finish_move_recycle(tx,admitted,&catalog,None,unix_ms_now())?;
                    Ok(json!({"known_refusal":crate::storage::error_failure(refusal),"directory_recycle":catalog.evidence()?}))
                }else{Err(FileError::EffectUncertain)}}
            }
        })?;
        self.manager.reconcile_directory_recycle_catalog(
            &self.actor,
            &self.plan.phases[source_ordinal].operation,
        )?;
        let source_fact = self
            .manager
            .store
            .tree_applied(&self.plan, source_ordinal)?
            .ok_or(FileError::EffectUncertain)?;
        let recycled: StoredSnapshot = serde_json::from_value(source_fact["actual"].clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        let private = self.manager.open_private(&self.plan.source_root)?;
        let source_native =
            private.open_move_directory(OsStr::new(&self.plan.recycle_id), recycled.into())?;
        let source_matches = self
            .verify_tree(
                &source_native,
                true,
                sha,
                c,
                g,
                AuthorizationPoint::RecoverReceipt,
                true,
            )
            .unwrap_or(false);
        drop(source_native);
        drop(private);
        let destination_fact = self
            .manager
            .store
            .tree_applied(&self.plan, self.plan.role("destination", 0)?)?
            .ok_or(FileError::EffectUncertain)?;
        let destination: StoredSnapshot =
            serde_json::from_value(destination_fact["actual"].clone())
                .map_err(|_| FileError::StorageIntegrity)?;
        let public_parent = self.manager.open_tree_public(
            &self.actor,
            &self.plan,
            &self.plan.destination_root,
            &self.plan.parent,
            false,
        )?;
        let destination_matches = match public_parent.open_directory(OsStr::new(&self.plan.name)) {
            Ok(public) => {
                let identity: StoredSnapshot = public.snapshot()?.into();
                identity.identity == destination.identity
                    && identity.creation_time == destination.creation_time
                    && self
                        .verify_tree(
                            &public,
                            false,
                            sha,
                            c,
                            g,
                            AuthorizationPoint::RecoverReceipt,
                            false,
                        )
                        .unwrap_or(false)
            }
            Err(_) => false,
        };
        drop(public_parent);
        let matched = source_matches && destination_matches;
        self.run_phase(self.plan.role("post_manifest",0)?,Some(sha),c,Some(g),Value::Null,|_manager,_actor,_plan,_admitted,_tx|{
            Ok(json!({"matched":matched,"source_matched":source_matches,"destination_matched":destination_matches,"sha256":sha,"source_receipt_operation":self.plan.phases[source_ordinal].operation}))
        })?;
        if matched {
            return Ok(());
        }
        self.restore_changed_source(sha, c, g)?;
        Err(FileError::Conflict)
    }

    fn verify_tree(
        &self,
        root: &NativeDirectory,
        source: bool,
        sha: &str,
        c: &AuthenticatedTransferContext,
        g: &dyn AuthorizationGuard,
        point: AuthorizationPoint,
        hash_bytes: bool,
    ) -> Result<bool, FileError> {
        g.authorize(c, &self.plan.descriptor, point)
            .map_err(file_error_from_core)?;
        let current = if point == AuthorizationPoint::RecoverReceipt {
            None
        } else {
            Some(self.check_current()?)
        };
        let nodes = manifest::inventory(root, self.plan.descriptor.total_bytes)?;
        if nodes.len() != self.plan.nodes.len() {
            return Ok(false);
        }
        let mut digest = Sha256::new();
        for (index, (original, current)) in self.plan.nodes.iter().zip(&nodes).enumerate() {
            if original.relative != current.relative {
                return Ok(false);
            }
            if !source {
                let (role, key) = if current.directory.is_some() {
                    ("metadata_dir", "snapshot")
                } else {
                    ("copy_file", "actual")
                };
                let known = self
                    .manager
                    .store
                    .tree_applied(&self.plan, self.plan.role(role, index)?)?
                    .ok_or(FileError::EffectUncertain)?;
                if current.file.is_some() && known["metadata_matched"] != true {
                    return Ok(false);
                }
                let actual: StoredSnapshot = serde_json::from_value(known[key].clone())
                    .map_err(|_| FileError::StorageIntegrity)?;
                let mut snapshot = current.snapshot()?;
                // Only the root itself is renamed from private to public.
                if index == 0 {
                    snapshot.change_time = actual.change_time;
                }
                if snapshot != actual {
                    return Ok(false);
                }
            }
            match (
                &original.directory,
                &current.directory,
                &original.file,
                &current.file,
            ) {
                (Some(left), Some(right), None, None) => {
                    if source {
                        if !left
                            .native()
                            .same_source(&right.native(), original.relative.is_empty())
                        {
                            return Ok(false);
                        }
                    } else if !left.native().same_copy(&right.native()) {
                        return Ok(false);
                    }
                }
                (None, None, Some(left), Some(right)) => {
                    if !file_copy_matches(left, right, source) {
                        return Ok(false);
                    }
                    if !hash_bytes {
                        continue;
                    }
                    let parent = manifest::open_relative(
                        root,
                        &current.relative[..current.relative.len() - 1],
                    )?;
                    let mut held = parent.reopen_move_file_source(
                        &OsString::from_wide(
                            current.relative.last().ok_or(FileError::StorageIntegrity)?,
                        ),
                        right.native(),
                        right.total_bytes,
                    )?;
                    let mut offset = 0;
                    while offset < right.total_bytes {
                        g.authorize(c, &self.plan.descriptor, point)
                            .map_err(file_error_from_core)?;
                        let length = (right.total_bytes - offset)
                            .min(u64::from(self.plan.descriptor.chunk_bytes))
                            as u32;
                        digest.update(held.read_range(right.native().digest()?, offset, length)?);
                        offset += u64::from(length);
                    }
                }
                _ => return Ok(false),
            }
        }
        if !hash_bytes {
            if let Some(current) = current {
                self.manager.recheck_tree_current(&self.actor, &self.plan, &current)?;
            }
            return Ok(true);
        }
        // An added/removed/replaced entry while hashing invalidates the whole
        // snapshot, even when aggregate bytes happen to match.
        let after = manifest::inventory(root, self.plan.descriptor.total_bytes)?;
        if nodes.len() != after.len()
            || nodes.iter().zip(&after).any(|(left, right)| {
                left.relative != right.relative
                    || left.snapshot().ok() != right.snapshot().ok()
                    || left
                        .file
                        .as_ref()
                        .zip(right.file.as_ref())
                        .is_some_and(|(left, right)| !file_copy_matches(left, right, true))
                    || left
                        .directory
                        .as_ref()
                        .zip(right.directory.as_ref())
                        .is_some_and(|(left, right)| {
                            !left.native().same_source(&right.native(), false)
                        })
            })
        {
            return Ok(false);
        }
        if let Some(current) = current {
            self.manager.recheck_tree_current(&self.actor, &self.plan, &current)?;
        }
        Ok(hex(&digest.finalize()) == sha)
    }

    fn restore_changed_source(
        &self,
        sha: &str,
        c: &AuthenticatedTransferContext,
        g: &dyn AuthorizationGuard,
    ) -> Result<(), FileError> {
        let mut parent = self.plan.source_parent.clone();
        let held = self.manager.open_tree_public(
            &self.actor,
            &self.plan,
            &self.plan.source_root,
            &parent,
            false,
        )?;
        let actual: StoredSnapshot = held.snapshot()?.into();
        if actual.identity != parent.snapshot.identity
            || actual.creation_time != parent.snapshot.creation_time
        {
            return Err(FileError::StaleReference);
        }
        parent.snapshot = actual;
        drop(held);
        let name = String::from_utf16(
            &self
                .plan
                .source
                .path
                .last()
                .ok_or(FileError::StorageIntegrity)?
                .name,
        )
        .map_err(|_| FileError::StorageIntegrity)?;
        let extra = self
            .manager
            .move_restore_payload(&self.plan.recycle_id, &parent, &name)?;
        let original: BoundEntry = serde_json::from_value(extra["source"].clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        let ordinal = self.plan.role("restore", 0)?;
        self.run_phase(ordinal,Some(sha),c,Some(g),extra,|manager,actor,plan,admitted,tx|{
            let native_parent=manager.open_tree_public(actor,plan,&plan.source_root,&parent,false)?;
            let(private,catalog)=manager.begin_move_restore(admitted,&plan.recycle_id,&parent,&name)?;
            manager.store.start_tree_phase(admitted,plan,ordinal)?;
            match private.restore_directory(OsStr::new(&plan.recycle_id),original.snapshot.into(),&native_parent,&name){
                Ok(actual)=>{PostgresLocalFileStore::finish_move_restore(tx,admitted,&catalog,Some(actual.into()),unix_ms_now())?;Ok(json!({"actual":StoredSnapshot::from(actual),"original_position_restored":true}))}
                Err(error)=>{if let Some(refusal)=native_refusal(error){PostgresLocalFileStore::finish_move_restore(tx,admitted,&catalog,None,unix_ms_now())?;
                    Ok(json!({"known_refusal":crate::storage::error_failure(refusal),"whole_source_retained":true}))}else{Err(FileError::EffectUncertain)}}
            }
        })?;
        Ok(())
    }
}
