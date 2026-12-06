use super::*;

pub(in crate::domain::cross_volume_move) fn cache_entries(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    context: &AuthenticatedTransferContext,
    descriptor: &UnifiedTransferDescriptor,
) -> Result<
    (
        RootBinding,
        String,
        String,
        String,
        Vec<retirement::CacheEntry>,
    ),
    FileError,
> {
    let (_, plan) = manager
        .store
        .tree_move_plan(&actor.task_owner(), &descriptor.identity.idempotency_key)?;
    manager.check_tree_identity(actor, &plan, descriptor, context)?;
    let result = manager.store.tree_result(&plan)?;
    if result.effect.state != LocalFileEffectState::Rejected || result.destination_applied {
        return Err(FileError::EffectUncertain);
    }
    let private = manager.open_private(&plan.destination_root)?;
    let original = manager
        .store
        .tree_phase(&plan, 0)?
        .and_then(|record| record.evidence)
        .ok_or(FileError::EffectUncertain)?;
    let metadata = manager
        .store
        .tree_applied(&plan, plan.role("metadata_dir", 0)?)?;
    let expected: StoredSnapshot =
        serde_json::from_value(metadata.as_ref().unwrap_or(&original)["snapshot"].clone())
            .map_err(|_| FileError::StorageIntegrity)?;
    let root = private.open_move_directory_stage(OsStr::new(&plan.stage_name), expected.into())?;
    let actual_root: StoredSnapshot = root.snapshot()?.into();
    let mut snapshots = BTreeMap::new();
    snapshots.insert(Vec::<Vec<u16>>::new(), actual_root);
    let mut entries = Vec::new();
    for (index, node) in plan.nodes.iter().enumerate().skip(1) {
        let (role, key) = if node.directory.is_some() {
            ("prepare_dir", "snapshot")
        } else {
            ("copy_file", "actual")
        };
        let known = manager.store.tree_applied(&plan, plan.role(role, index)?)?;
        if let Some(known) = known {
            let metadata = if node.directory.is_some() {
                manager
                    .store
                    .tree_applied(&plan, plan.role("metadata_dir", index)?)?
            } else {
                None
            };
            let expected: StoredSnapshot =
                serde_json::from_value(metadata.as_ref().unwrap_or(&known)[key].clone())
                    .map_err(|_| FileError::StorageIntegrity)?;
            let parent = manifest::open_relative(&root, &node.relative[..node.relative.len() - 1])?;
            let actual: StoredSnapshot = parent
                .metadata_batch(&[OsString::from_wide(
                    node.relative.last().ok_or(FileError::StorageIntegrity)?,
                )])?
                .pop()
                .ok_or(FileError::StorageIntegrity)??
                .into();
            if actual.identity != expected.identity
                || actual.creation_time != expected.creation_time
            {
                return Err(FileError::Conflict);
            }
            snapshots.insert(node.relative.clone(), actual);
        } else if let Some(file) = &node.file {
            if let Some(prepared) = manager
                .store
                .tree_applied(&plan, plan.role("prepare_file", index)?)?
            {
                let metadata = manager
                    .store
                    .tree_applied(&plan, plan.role("metadata_file", index)?)?;
                let known: StoredSnapshot = if let Some(metadata) = metadata {
                    let proof: StoredMetadataProof =
                        serde_json::from_value(metadata["metadata_proof"].clone())
                            .map_err(|_| FileError::StorageIntegrity)?;
                    proof.after
                } else {
                    serde_json::from_value(prepared["initial"].clone())
                        .map_err(|_| FileError::StorageIntegrity)?
                };
                entries.push(retirement::owned_file(
                    manager,
                    &plan.destination_root,
                    &format!("{}-f-{index}", plan.stage_name),
                    known,
                    file.total_bytes,
                )?);
            }
        }
    }
    drop(root);
    drop(private);
    let mut paths: Vec<_> = snapshots.keys().cloned().collect();
    paths.sort_by(|left, right| right.len().cmp(&left.len()).then(right.cmp(left)));
    for path in paths {
        let mut relative = Vec::new();
        for depth in 0..path.len() {
            relative.push(retirement::CachePart {
                name: path[depth].clone(),
                snapshot: *snapshots
                    .get(&path[..=depth])
                    .ok_or(FileError::StorageIntegrity)?,
            });
        }
        entries.push(retirement::CacheEntry {
            name: plan.stage_name.clone(),
            root: actual_root,
            relative,
            operation: String::new(),
        });
    }
    Ok((
        plan.destination_root.clone(),
        plan.staging_id.clone(),
        plan.operation_id.clone(),
        plan.digest()?,
        entries,
    ))
}
