use super::*;

impl DirectoryMovePlan {
    pub(super) fn digest(&self) -> Result<String, FileError> {
        if let Some(digest) = self.digest_cache.get() {
            return Ok(digest.clone());
        }
        self.validate()?;
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(self).map_err(|_| FileError::StorageIntegrity)?,
        ));
        let _ = self.digest_cache.set(digest.clone());
        Ok(digest)
    }
    pub(super) fn role(&self, role: &str, node: usize) -> Result<usize, FileError> {
        self.phases
            .iter()
            .position(|phase| phase.role == role && phase.node == node)
            .ok_or(FileError::StorageIntegrity)
    }
    pub(super) fn source_object(&self) -> Result<TransferObjectRef, FileError> {
        let version = hex(&Sha256::digest(
            serde_json::to_vec(&self.nodes).map_err(|_| FileError::StorageIntegrity)?,
        ));
        Ok(TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: identity_anchor(self.source.snapshot.identity),
            version,
            binding_generation: self.source.generation,
        })
    }
    pub(super) fn sink_object(&self) -> Result<TransferObjectRef, FileError> {
        let version = hex(&Sha256::digest(
            serde_json::to_vec(&(&self.parent, &self.name, &self.nodes))
                .map_err(|_| FileError::StorageIntegrity)?,
        ));
        Ok(TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: self.staging_id.clone(),
            version,
            binding_generation: self.parent.generation,
        })
    }
    pub(super) fn validate(&self) -> Result<(), FileError> {
        validate_operation(&self.operation_id)?;
        validate_new_name(&self.name)?;
        validate_transfer_sha256(&self.request_digest).map_err(|_| FileError::StorageIntegrity)?;
        if self.version != 1
            || self.kind != "cross_volume_directory_move"
            || self.actor_binding.is_empty()
            || !self.source.snapshot.directory
            || self.source.path.is_empty()
            || !self.parent.snapshot.directory
            || self.source_root.network
            || self.destination_root.network
            || self.source_root.private_control.is_none()
            || self.destination_root.private_control.is_none()
            || self.source_root.security_generation == 0
            || self.destination_root.security_generation == 0
            || self.source_root.identity.volume() != self.source.snapshot.identity.volume()
            || self.destination_root.identity.volume() != self.parent.snapshot.identity.volume()
            || self.source.snapshot.identity.volume() == self.parent.snapshot.identity.volume()
            || self.source.root_id != self.source_root.root_id
            || self.parent.root_id != self.destination_root.root_id
            || self.source.generation != self.source_root.security_generation
            || self.parent.generation != self.destination_root.security_generation
            || self.nodes.is_empty()
            || self.nodes.len() > TREE_LIMIT
            || !self.nodes[0].relative.is_empty()
            || self.nodes[0].snapshot()? != self.source.snapshot
            || self.nodes[0].directory.is_none()
            || self.stage_name != format!("stage-{}", self.staging_id)
            || self.staging_id.is_empty()
            || self.descriptor.direction != TransferDirection::LocalCopy
            || self.descriptor.identity.idempotency_key != self.operation_id
            || self.descriptor.source != self.source_object()?
            || self.descriptor.sink != self.sink_object()?
        {
            return Err(FileError::StorageIntegrity);
        }
        if self.source.path.last().is_none_or(|part| {
            part.identity != self.source.snapshot.identity
                || part.creation_time != Some(self.source.snapshot.creation_time)
        }) {
            return Err(FileError::StorageIntegrity);
        }
        let mut parent = self.source.clone();
        parent.path.pop();
        parent.snapshot = self.source_parent.snapshot;
        parent.directory_bindings = self.source_parent.directory_bindings.clone();
        if parent != self.source_parent || !self.source_parent.snapshot.directory {
            return Err(FileError::StorageIntegrity);
        }
        let mut offset = 0u64;
        let mut paths = BTreeSet::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let snapshot = node.snapshot()?;
            if node.offset != offset
                || node.relative.len() > TREE_DEPTH
                || !paths.insert(node.relative.clone())
                || snapshot.identity.volume() != self.source.snapshot.identity.volume()
                || snapshot.creation_time <= 0
                || (index > 0 && node.relative.is_empty())
            {
                return Err(FileError::StorageIntegrity);
            }
            for name in &node.relative {
                validate_new_name(
                    &String::from_utf16(name).map_err(|_| FileError::StorageIntegrity)?,
                )?;
            }
            if index > 0
                && !self.nodes[..index].iter().any(|parent| {
                    parent.directory.is_some()
                        && parent.relative == node.relative[..node.relative.len() - 1]
                })
            {
                return Err(FileError::StorageIntegrity);
            }
            if let Some(dir) = &node.directory {
                dir.native().validate()?;
            }
            if let Some(file) = &node.file {
                file.native().digest()?;
            }
            offset = offset
                .checked_add(node.length())
                .ok_or(FileError::LimitExceeded)?;
        }
        self.descriptor
            .validate()
            .map_err(|_| FileError::StorageIntegrity)?;
        check_download_chunk_budget(&self.descriptor)?;
        if offset != self.descriptor.total_bytes
            || self.phases
                != phases(
                    &self.actor_binding,
                    &self.operation_id,
                    &self.request_digest,
                    &self.nodes,
                )?
        {
            return Err(FileError::StorageIntegrity);
        }
        Ok(())
    }
}

pub(super) fn phases(
    actor: &str,
    operation: &str,
    digest: &str,
    nodes: &[TreeNode],
) -> Result<Vec<TreePhase>, FileError> {
    let mut result = vec![TreePhase {
        role: "prepare_root".into(),
        node: 0,
        operation: operation.into(),
    }];
    let mut push = |role: &str, node: usize| -> Result<(), FileError> {
        result.push(TreePhase {
            role: role.into(),
            node,
            operation: phase_operation(actor, operation, digest, &format!("tree.{role}.{node}"))?,
        });
        Ok(())
    };
    for (index, node) in nodes.iter().enumerate().skip(1) {
        if node.directory.is_some() {
            push("prepare_dir", index)?;
        }
    }
    for role in ["prepare_file", "metadata_file", "copy_file"] {
        for (index, node) in nodes.iter().enumerate() {
            if node.file.is_some() {
                push(role, index)?;
            }
        }
    }
    for (index, node) in nodes.iter().enumerate().rev() {
        if node.directory.is_some() {
            push("metadata_dir", index)?;
        }
    }
    for role in ["destination", "source", "post_manifest", "restore"] {
        push(role, 0)?;
    }
    Ok(result)
}

pub(super) fn open_relative(
    root: &NativeDirectory,
    relative: &[Vec<u16>],
) -> Result<NativeDirectory, FileError> {
    let mut directory = root.clone();
    for part in relative {
        directory = directory.open_directory(&OsString::from_wide(part))?;
    }
    Ok(directory)
}

pub(super) fn inventory(
    root: &NativeDirectory,
    max_bytes: u64,
) -> Result<Vec<TreeNode>, FileError> {
    let mut nodes = vec![TreeNode {
        relative: Vec::new(),
        directory: Some(root.move_directory_metadata()?.into()),
        file: None,
        offset: 0,
    }];
    let mut pending = VecDeque::from([Vec::<Vec<u16>>::new()]);
    let mut total = 0u64;
    while let Some(relative) = pending.pop_front() {
        let directory = open_relative(root, &relative)?;
        let before = directory.move_directory_metadata()?;
        let mut skip = 0;
        loop {
            let (mut names, more) = directory.list_page(skip, 128)?;
            names.sort_by_key(|name| name.encode_wide().collect::<Vec<_>>());
            let snapshots = directory.metadata_batch(&names)?;
            if snapshots.len() != names.len() {
                return Err(FileError::StorageIntegrity);
            }
            for (name, snapshot) in names.iter().zip(snapshots) {
                let snapshot = snapshot?;
                let mut path = relative.clone();
                path.push(name.encode_wide().collect());
                if nodes.len() >= TREE_LIMIT || path.len() > TREE_DEPTH {
                    return Err(FileError::LimitExceeded);
                }
                let (dir, file) = if snapshot.directory {
                    let child = directory.open_directory(name)?;
                    let metadata = child.move_directory_metadata()?;
                    if metadata.source != snapshot {
                        return Err(FileError::StaleReference);
                    }
                    pending.push_back(path.clone());
                    (Some(metadata.into()), None)
                } else {
                    let held = directory.open_move_file_source(
                        name,
                        snapshot,
                        max_bytes.saturating_sub(total),
                    )?;
                    let metadata = held.metadata()?;
                    total = total
                        .checked_add(metadata.total_bytes)
                        .ok_or(FileError::LimitExceeded)?;
                    if total > max_bytes {
                        return Err(FileError::LimitExceeded);
                    }
                    (None, Some(metadata.into()))
                };
                nodes.push(TreeNode {
                    relative: path,
                    directory: dir,
                    file,
                    offset: 0,
                });
            }
            skip += names.len();
            if !more {
                break;
            }
            if names.is_empty() {
                return Err(FileError::StaleReference);
            }
        }
        if !before.same_source(&directory.move_directory_metadata()?, false) {
            return Err(FileError::StaleReference);
        }
    }
    // Global path order is deterministic; each parent precedes its children.
    nodes.sort_by(|left, right| left.relative.cmp(&right.relative));
    let mut offset = 0u64;
    for node in &mut nodes {
        node.offset = offset;
        offset += node.length();
    }
    Ok(nodes)
}
