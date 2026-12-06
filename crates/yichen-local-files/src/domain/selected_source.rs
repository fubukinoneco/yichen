use super::*;
use std::path::{Component, Path, Prefix};

pub(super) const SOURCE_PROOF_BYTES: usize = 262_144;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SourceLocation {
    BoundRoot {
        root: RootBinding,
        entry: BoundEntry,
    },
    NativeOwnerSelection(NativeSelectedSource),
}
impl SourceLocation {
    pub(super) fn snapshot(&self) -> StoredSnapshot {
        match self {
            Self::BoundRoot { entry, .. } => entry.snapshot,
            Self::NativeOwnerSelection(proof) => proof.snapshot,
        }
    }
    pub(super) fn bound(&self) -> Result<(&RootBinding, &BoundEntry), FileError> {
        match self {
            Self::BoundRoot { root, entry } => Ok((root, entry)),
            Self::NativeOwnerSelection(_) => Err(FileError::Denied),
        }
    }
    pub(super) fn name(&self) -> Result<&[u16], FileError> {
        match self {
            Self::BoundRoot { entry, .. } => entry.path.last().map(|part| part.name.as_slice()),
            Self::NativeOwnerSelection(proof) => proof.route.components.last().map(Vec::as_slice),
        }
        .ok_or(FileError::StorageIntegrity)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum RoutePrefix {
    Drive { letter: u8 },
    Unc { server: Vec<u16>, share: Vec<u16> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SelectedRoute {
    pub prefix: RoutePrefix,
    pub components: Vec<Vec<u16>>,
}
impl SelectedRoute {
    fn from_path(path: &Path) -> Result<Self, FileError> {
        let route = Self::from_directory_path(path)?;
        route.validate()?;
        Ok(route)
    }
    pub(super) fn from_directory_path(path: &Path) -> Result<Self, FileError> {
        if !path.is_absolute() {
            return Err(FileError::InvalidRequest);
        }
        let mut parts = path.components();
        let prefix = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => RoutePrefix::Drive {
                    letter: letter.to_ascii_uppercase(),
                },
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    RoutePrefix::Unc {
                        server: server.encode_wide().collect(),
                        share: share.encode_wide().collect(),
                    }
                }
                _ => return Err(FileError::InvalidRequest),
            },
            _ => return Err(FileError::InvalidRequest),
        };
        let mut components = Vec::new();
        for part in parts {
            match part {
                Component::RootDir => {}
                Component::Normal(name) => components.push(name.encode_wide().collect()),
                _ => return Err(FileError::InvalidRequest),
            }
        }
        let route = Self { prefix, components };
        route.validate_parts(true)?;
        Ok(route)
    }
    fn validate(&self) -> Result<(), FileError> {
        self.validate_parts(false)
    }
    fn validate_parts(&self, directory: bool) -> Result<(), FileError> {
        let valid_name = |name: &[u16]| {
            !name.is_empty()
                && name.len() <= 255
                && name != [u16::from(b'.')]
                && name != [u16::from(b'.'); 2]
                && !name
                    .iter()
                    .any(|c| [0, u16::from(b'\\'), u16::from(b'/'), u16::from(b':')].contains(c))
        };
        if (!directory && self.components.is_empty())
            || self.components.len() > 511
            || self.components.iter().any(|name| !valid_name(name))
        {
            return Err(FileError::InvalidRequest);
        }
        match &self.prefix {
            RoutePrefix::Drive { letter } if letter.is_ascii_uppercase() => {}
            RoutePrefix::Unc { server, share } if valid_name(server) && valid_name(share) => {}
            _ => return Err(FileError::InvalidRequest),
        }
        Ok(())
    }
}

/// Host-private native location. The route is only a reopen candidate, never a
/// catalog root, a member selector, or evidence that a same-name file is current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeSelectedSource {
    route: SelectedRoute,
    network: bool,
    trusted_source_utf16: Vec<u16>,
    continuity: RootContinuityEvidence,
    pub snapshot: StoredSnapshot,
}
impl NativeSelectedSource {
    pub(super) fn is_local_kernel_source(&self) -> bool {
        !self.network && matches!(self.continuity.provider, RootWindowsProvider::LocalKernelVolume)
    }
    pub(super) fn is_qualified_network_source(&self) -> bool {
        self.network && self.continuity.version == 2
            && self.continuity.scheme == self.snapshot.identity.scheme_name()
            && self.continuity.directories.first().is_some_and(|parent|
                parent.identity.scheme() == self.snapshot.identity.scheme()
                    && parent.identity.volume() == self.snapshot.identity.volume()
                    && validate_continuity_evidence(&self.continuity, parent.identity, true,
                        &self.trusted_source_utf16).is_ok())
    }
}

pub(super) fn check_personal_receiver_source(record: &crate::native_source_preparation::StoredNativeSourcePreparation,
    owner: &TrustedFileActor, operation: &str, source: &UploadPreparationSource) -> Result<(), FileError> {
    let proof = decode(record, &owner.task_owner(), operation)?;
    if proof.object != source.source || proof.location.snapshot().length != source.total_bytes {
        return Err(FileError::Conflict);
    }
    Ok(())
}

pub(super) struct SelectedSourceAncestors {
    // The child also retains its native parent chain. These opaque caps permit
    // current same-handle directory checks without reopening its route per chunk.
    directories: Vec<NativeDirectory>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeSourceProof {
    version: u8,
    owner_binding: String,
    operation_id: String,
    route: SelectedRoute,
    location: SourceLocation,
    object: TransferObjectRef,
}

fn proof_version(location: &SourceLocation) -> u8 {
    let evidence = match location {
        SourceLocation::BoundRoot { root, .. } => root.continuity.as_ref(),
        SourceLocation::NativeOwnerSelection(native) => Some(&native.continuity),
    };
    if evidence.is_some_and(|proof| proof.version == 2) { 2 } else { 1 }
}

/// Native-only original-operation metadata. This contains no host route or
/// filesystem proof and is not a canonical task or remote authorization grant.
pub struct NativeFileSourcePreparation {
    pub operation_id: String,
    pub object: TransferObjectRef,
    pub total_bytes: u64,
    pub created_at_unix_ms: u64,
}

fn selection_digest(
    owner: &str,
    operation: &str,
    route: &SelectedRoute,
    location: &SourceLocation,
) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(
        serde_json::to_vec(&(owner, operation, route, location))
            .map_err(|_| FileError::StorageIntegrity)?,
    )))
}

fn decode(
    record: &crate::native_source_preparation::StoredNativeSourcePreparation,
    owner: &str,
    operation: &str,
) -> Result<NativeSourceProof, FileError> {
    let proof: NativeSourceProof =
        serde_json::from_value(record.proof.clone()).map_err(|_| FileError::StorageIntegrity)?;
    proof
        .route
        .validate()
        .map_err(|_| FileError::StorageIntegrity)?;
    let snapshot = proof.location.snapshot();
    if record.kind != crate::native_source_preparation::SourcePreparationKind::NativeOwnerSelection
        || !matches!(proof.version, 1 | 2) || proof.version != proof_version(&proof.location)
        || proof.owner_binding != owner
        || proof.operation_id != operation
        || proof.object.domain != "system.local_file_manager"
        || proof.object.binding_generation != 1
        || proof.object.object_id.len() != 64
        || !proof
            .object
            .object_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || snapshot.directory
        || snapshot.creation_time <= 0
        || proof.object.version != object_revision(snapshot)
        || selection_digest(owner, operation, &proof.route, &proof.location)?
            != record.selection_digest
    {
        return Err(FileError::StorageIntegrity);
    }
    match &proof.location {
        SourceLocation::BoundRoot { root, entry } => {
            validate_root_continuity(root)?;
            require_selected_source_readiness(root.network, root.identity, root.continuity.as_ref())?;
            if root.root_id != entry.root_id
                || root.security_generation != entry.generation
                || entry.path.is_empty()
                || entry.path.last().is_none_or(|part| {
                    part.identity != snapshot.identity
                        || part.creation_time != Some(snapshot.creation_time)
                })
            {
                return Err(FileError::StorageIntegrity);
            }
            let mut route = PathBuf::from(OsString::from_wide(&root.host_path_utf16));
            for part in &entry.path {
                route.push(OsString::from_wide(&part.name));
            }
            if SelectedRoute::from_path(&route).ok().as_ref() != Some(&proof.route) {
                return Err(FileError::StorageIntegrity);
            }
        }
        SourceLocation::NativeOwnerSelection(native) => {
            let parent_identity = native.continuity.directories.first()
                .ok_or(FileError::StorageIntegrity)?.identity;
            validate_continuity_evidence(&native.continuity, parent_identity,
                native.network, &native.trusted_source_utf16)?;
            require_selected_source_readiness(native.network, snapshot.identity, Some(&native.continuity))?;
            if native.route != proof.route
                || native.continuity.scheme != snapshot.identity.scheme_name()
                || native.continuity.directories.len() != native.route.components.len()
                || native.continuity.directories.iter().any(|part| {
                    part.creation_time <= 0
                        || part.identity.volume() != snapshot.identity.volume()
                        || part.identity.scheme() != snapshot.identity.scheme()
                })
            {
                return Err(FileError::StorageIntegrity);
            }
        }
    }
    Ok(proof)
}

fn check_limits(limits: FileTransferLimits, snapshot: StoredSnapshot) -> Result<(), FileError> {
    if limits.max_chunk_bytes == 0
        || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES
        || snapshot.length > limits.max_object_bytes
    {
        return Err(FileError::LimitExceeded);
    }
    Ok(())
}

fn require_selected_source_readiness(network: bool, identity: StoredIdentity,
    continuity: Option<&RootContinuityEvidence>) -> Result<(), FileError> {
    if network && matches!(identity, StoredIdentity::WindowsFileIndex64 { .. })
        && continuity.is_none_or(|proof| proof.version != 2
            || proof.scheme != identity.scheme_name()
            || !matches!(proof.provider, RootWindowsProvider::WindowsLanmanRedirector { .. })) {
        return Err(FileError::SourceUnsupported);
    }
    Ok(())
}

impl LocalFileManager {
    pub(super) fn check_selected_mapping(&self, route: &SelectedRoute, network: bool,
        source: &[u16]) -> Result<(), FileError> {
        if !network { return Ok(()); }
        let RoutePrefix::Drive { letter } = route.prefix else { return Err(FileError::SourceUnsupported); };
        let current = self.native.resolve_drive(yichen_file_native::LogicalDrive::new(letter)?, None)?;
        if !current.network || current.source.encode_wide().collect::<Vec<_>>() != source {
            return Err(FileError::StaleReference);
        }
        Ok(())
    }
    pub(super) fn qualify_selected_source_owner(
        &self,
        owner: &TrustedFileActor,
    ) -> Result<Option<String>, FileError> {
        self.check_actor(owner)?;
        if !owner.is_local_owner() {
            return Err(FileError::Denied);
        }
        // The production adapter qualifies the exact captured native profile,
        // device and epoch here, without requiring an activated server or root.
        Ok(self
            .authorization
            .action_snapshot(owner)?
            .map(|view| view.revision_key().to_owned()))
    }

    pub(super) fn recheck_selected_source_owner(
        &self,
        owner: &TrustedFileActor,
        before: &Option<String>,
    ) -> Result<(), FileError> {
        if &self.qualify_selected_source_owner(owner)? != before {
            return Err(FileError::StaleReference);
        }
        Ok(())
    }

    fn selected_parent(
        &self,
        route: &SelectedRoute,
        expected: Option<&NativeSelectedSource>,
    ) -> Result<
        (
            NativeDirectory,
            ConnectedRoot,
            RootContinuityEvidence,
            SelectedSourceAncestors,
        ),
        FileError,
    > {
        route.validate()?;
        let RoutePrefix::Drive { letter } = &route.prefix else {
            // The current native continuity provider cannot prove an unverified
            // UNC provider. Existing explicitly bound UNC handling is unchanged.
            return Err(FileError::Unavailable);
        };
        let drive = yichen_file_native::LogicalDrive::new(*letter)?;
        let connected = self.native.resolve_drive(drive, None)?;
        if expected.is_some_and(|proof| {
            proof.network != connected.network
                || proof.trusted_source_utf16 != connected.source.encode_wide().collect::<Vec<_>>()
        }) {
            return Err(FileError::StaleReference);
        }
        let mut parent = self.native.open_connected(
            &connected,
            expected.map(|proof| proof.snapshot.identity.scheme()),
            None,
        )?;
        let mut directories = vec![parent.clone()];
        let exclusions = self.private_exclusions()?;
        Self::assert_public_entity(&exclusions, &parent.snapshot()?.into())?;
        for name in &route.components[..route.components.len() - 1] {
            Self::assert_public_name(&exclusions, parent.snapshot()?.into(), name)?;
            parent = parent.open_directory(&OsString::from_wide(name))?;
            directories.push(parent.clone());
            Self::assert_public_entity(&exclusions, &parent.snapshot()?.into())?;
        }
        let continuity = root_continuity(&parent)?;
        let parent_identity = continuity.directories.first().ok_or(FileError::StorageIntegrity)?.identity;
        validate_continuity_evidence(&continuity, parent_identity, connected.network,
            &connected.source.encode_wide().collect::<Vec<_>>())?;
        require_selected_source_readiness(connected.network, parent_identity, Some(&continuity))?;
        let continuity = if connected.network { continuity } else { require_strict_continuity_v1(continuity)? };
        if let Some(proof) = expected {
            if continuity_contradiction(&proof.continuity, &continuity)?.is_some() {
                return Err(FileError::StaleReference);
            }
        }
        let current = self.native.resolve_drive(drive, None)?;
        if current.network != connected.network || current.source != connected.source {
            return Err(FileError::StaleReference);
        }
        Ok((
            parent,
            connected,
            continuity,
            SelectedSourceAncestors { directories },
        ))
    }

    pub(super) fn check_selected_source_held(
        &self,
        owner: &TrustedFileActor,
        proof: &NativeSelectedSource,
        file: &NativeFile,
        ancestors: &SelectedSourceAncestors,
    ) -> Result<(), FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        self.check_selected_mapping(&proof.route, proof.network, &proof.trusted_source_utf16)?;
        let exclusions = self.private_exclusions()?;
        if ancestors.directories.len() != proof.continuity.directories.len()
            || ancestors.directories.len() != proof.route.components.len()
        {
            return Err(FileError::StorageIntegrity);
        }
        for ((directory, expected), name) in ancestors
            .directories
            .iter()
            .zip(proof.continuity.directories.iter().rev())
            .zip(&proof.route.components)
        {
            let actual: StoredSnapshot = directory.snapshot()?.into();
            if !actual.directory
                || actual.identity != expected.identity
                || actual.creation_time != expected.creation_time
            {
                return Err(FileError::StaleReference);
            }
            Self::assert_public_entity(&exclusions, &actual)?;
            Self::assert_public_name(&exclusions, actual, name)?;
        }
        let actual: StoredSnapshot = file.snapshot()?.into();
        Self::assert_public_entity(&exclusions, &actual)?;
        if actual != proof.snapshot {
            return Err(FileError::Conflict);
        }
        self.check_selected_mapping(&proof.route, proof.network, &proof.trusted_source_utf16)?;
        self.recheck_selected_source_owner(owner, &qualification)
    }

    fn source_from_proof(
        self: &Arc<Self>,
        owner: &TrustedFileActor,
        proof: NativeSourceProof,
        limits: FileTransferLimits,
    ) -> Result<LocalFileTransferSource, FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        check_limits(limits, proof.location.snapshot())?;
        let (file, selection_ancestors) = match &proof.location {
            SourceLocation::BoundRoot { root, entry } => {
                let current = self.root(&root.root_id)?;
                require_selected_source_readiness(current.network, current.identity, current.continuity.as_ref())?;
                if current.security_generation != root.security_generation
                    || current.identity != root.identity
                {
                    return Err(FileError::StaleReference);
                }
                self.check_published(owner, &current)?;
                self.authorization.authorize(
                    owner,
                    &self.target(&current, entry),
                    ServerFileAction::Download,
                )?;
                (self.open_file(owner, &current, entry, false)?, None)
            }
            SourceLocation::NativeOwnerSelection(native) => {
                let (parent, _, _, ancestors) =
                    self.selected_parent(&native.route, Some(native))?;
                let name = native
                    .route
                    .components
                    .last()
                    .ok_or(FileError::StorageIntegrity)?;
                Self::assert_public_name(
                    &self.private_exclusions()?,
                    parent.snapshot()?.into(),
                    name,
                )?;
                let file = parent.open_file(&OsString::from_wide(name), false)?;
                self.check_selected_source_held(owner, native, &file, &ancestors)?;
                (file, Some(ancestors))
            }
        };
        if StoredSnapshot::from(file.snapshot()?) != proof.location.snapshot() {
            return Err(FileError::Conflict);
        }
        self.recheck_selected_source_owner(owner, &qualification)?;
        Ok(LocalFileTransferSource {
            manager: self.clone(),
            actor: owner.clone(),
            location: proof.location,
            file,
            object: proof.object,
            max_chunk_bytes: limits.max_chunk_bytes,
            selection_operation: Some(proof.operation_id),
            selection_ancestors,
        })
    }

    /// Only the current native picker composition supplies this path. Reads are
    /// strict held-handle operations; no catalog enrollment, remote ref or scan.
    pub fn prepare_selected_file_source(
        self: &Arc<Self>,
        owner: &TrustedFileActor,
        operation_id: &str,
        selected_path: &Path,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSource, FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        validate_operation(operation_id)?;
        let route = SelectedRoute::from_path(selected_path)?;
        if let Some(record) = self
            .store
            .native_source_preparation(&owner.task_owner(), operation_id)?
        {
            let proof = decode(&record, &owner.task_owner(), operation_id)?;
            if proof.route != route {
                return Err(FileError::Conflict);
            }
            return self.source_from_proof(owner, proof, limits);
        }
        let (location, file, selection_ancestors) = if let Some((root, components)) =
            self.selected_root_binding(selected_path)?
        {
            require_selected_source_readiness(root.network, root.identity, root.continuity.as_ref())?;
            let entry = self.open_selected_bound_entry(owner, &root, components, false)?;
            let file = self.open_file(owner, &root, &entry, false)?;
            (SourceLocation::BoundRoot { root, entry }, file, None)
        } else {
            let (parent, connected, continuity, ancestors) = self.selected_parent(&route, None)?;
            let name = route.components.last().ok_or(FileError::InvalidRequest)?;
            Self::assert_public_name(&self.private_exclusions()?, parent.snapshot()?.into(), name)?;
            let file = parent.open_file(&OsString::from_wide(name), false)?;
            let snapshot: StoredSnapshot = file.snapshot()?.into();
            let native = NativeSelectedSource {
                route: route.clone(),
                network: connected.network,
                trusted_source_utf16: connected.source.encode_wide().collect(),
                continuity,
                snapshot,
            };
            self.check_selected_source_held(owner, &native, &file, &ancestors)?;
            (
                SourceLocation::NativeOwnerSelection(native),
                file,
                Some(ancestors),
            )
        };
        check_limits(limits, location.snapshot())?;
        if location.snapshot().creation_time <= 0 {
            return Err(FileError::Unavailable);
        }
        self.recheck_selected_source_owner(owner, &qualification)?;
        let digest = selection_digest(&owner.task_owner(), operation_id, &route, &location)?;
        let proof = NativeSourceProof {
            version: proof_version(&location),
            owner_binding: owner.task_owner(),
            operation_id: operation_id.into(),
            route,
            object: TransferObjectRef {
                domain: "system.local_file_manager".into(),
                object_id: token()?,
                version: object_revision(location.snapshot()),
                binding_generation: 1,
            },
            location,
        };
        let value = serde_json::to_value(&proof).map_err(|_| FileError::StorageIntegrity)?;
        if serde_json::to_vec(&value)
            .map_err(|_| FileError::StorageIntegrity)?
            .len()
            > SOURCE_PROOF_BYTES
        {
            return Err(FileError::LimitExceeded);
        }
        let record = self.store.save_native_source_preparation(
            &owner.task_owner(),
            operation_id,
            crate::native_source_preparation::SourcePreparationKind::NativeOwnerSelection,
            &digest,
            &value,
            now,
        )?;
        let saved = decode(&record, &owner.task_owner(), operation_id)?;
        if saved.location.snapshot() != StoredSnapshot::from(file.snapshot()?) {
            return Err(FileError::Conflict);
        }
        self.recheck_selected_source_owner(owner, &qualification)?;
        Ok(LocalFileTransferSource {
            manager: self.clone(),
            actor: owner.clone(),
            location: saved.location,
            file,
            object: saved.object,
            max_chunk_bytes: limits.max_chunk_bytes,
            selection_operation: Some(operation_id.into()),
            selection_ancestors,
        })
    }

    pub fn lookup_selected_file_source_preparation(
        &self,
        owner: &TrustedFileActor,
        operation_id: &str,
    ) -> Result<NativeFileSourcePreparation, FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        validate_operation(operation_id)?;
        let record = self
            .store
            .native_source_preparation(&owner.task_owner(), operation_id)?
            .ok_or(FileError::NotFound)?;
        let proof = decode(&record, &owner.task_owner(), operation_id)?;
        self.recheck_selected_source_owner(owner, &qualification)?;
        Ok(NativeFileSourcePreparation {
            operation_id: operation_id.into(),
            object: proof.object,
            total_bytes: proof.location.snapshot().length,
            created_at_unix_ms: record.created_at,
        })
    }

    /// Reopens only this operation's exact entity and immutable version. It does
    /// not find IDs by enumeration or turn a route into a replacement selection.
    pub fn reopen_selected_file_source(
        self: &Arc<Self>,
        owner: &TrustedFileActor,
        operation_id: &str,
        limits: FileTransferLimits,
        _now: u64,
    ) -> Result<LocalFileTransferSource, FileError> {
        self.qualify_selected_source_owner(owner)?;
        validate_operation(operation_id)?;
        let record = self
            .store
            .native_source_preparation(&owner.task_owner(), operation_id)?
            .ok_or(FileError::NotFound)?;
        self.source_from_proof(
            owner,
            decode(&record, &owner.task_owner(), operation_id)?,
            limits,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_source_preparation::{SourcePreparationKind, StoredNativeSourcePreparation};
    #[test]
    fn network_id64_selected_source_requires_honest_v2_without_weakening_local_or_strict_v1() {
        let local = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] };
        let network = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 8 };
        assert_eq!(require_selected_source_readiness(true, network, None), Err(FileError::SourceUnsupported));
        assert_eq!(require_selected_source_readiness(false, local, None), Ok(()));
        assert_eq!(require_selected_source_readiness(true, local, None), Ok(()),
            "existing strict ID128 selection still has its original separate proof checks");
        let mut proof = RootContinuityEvidence {
            version: 2, scheme: network.scheme_name().into(),
            provider: RootWindowsProvider::WindowsLanmanRedirector { remote_source_utf16: vec![7] },
            filesystem_name_utf16: vec![], volume_serial: 0,
            volume_observation: Some(crate::RootVolumeObservation::Unavailable { windows_error: 50 }),
            directories: vec![StoredDirectoryIdentityProof { identity: network, creation_time: 1 }],
            remote_protocol: RootRemoteProtocolObservation::Unavailable { windows_error: 998 },
            session_encryption: None,
        };
        assert_eq!(require_selected_source_readiness(true, network, Some(&proof)), Ok(()));
        proof.version = 1;
        assert_eq!(require_selected_source_readiness(true, network, Some(&proof)), Err(FileError::SourceUnsupported));
    }
    #[test]
    fn route_preserves_utf16_components_and_is_not_a_display_or_parent_traversal() {
        let normal = SelectedRoute::from_path(Path::new(r"I:\synthetic\source.bin")).unwrap();
        assert_eq!(
            normal,
            SelectedRoute::from_path(Path::new(r"\\?\i:\synthetic\source.bin")).unwrap()
        );
        assert_eq!(
            normal.components.last().unwrap(),
            &"source.bin".encode_utf16().collect::<Vec<_>>()
        );
        for bad in [
            r"relative\file",
            r"I:\",
            r"I:\synthetic\..\file",
            r"I:\synthetic\file:stream",
        ] {
            assert_eq!(
                SelectedRoute::from_path(Path::new(bad)),
                Err(FileError::InvalidRequest)
            );
        }
    }

    #[test]
    fn native_selection_proof_kind_and_local_generation_cannot_be_reinterpreted() {
        let route = SelectedRoute {
            prefix: RoutePrefix::Drive { letter: b'I' },
            components: vec![vec![0xd800, b'.' as u16, b'b' as u16]],
        };
        let identity = StoredIdentity::WindowsFileId128 {
            volume: 1,
            file_id: [1; 16],
        };
        let snapshot = StoredSnapshot {
            identity,
            directory: false,
            length: 8,
            creation_time: 1,
            last_write_time: 2,
            change_time: 3,
            attributes: 0,
        };
        let location = SourceLocation::NativeOwnerSelection(NativeSelectedSource {
            route: route.clone(),
            network: false,
            trusted_source_utf16: "I:\\".encode_utf16().collect(),
            continuity: RootContinuityEvidence {
                version: 1,
                scheme: identity.scheme_name().into(),
                provider: crate::RootWindowsProvider::LocalKernelVolume,
                filesystem_name_utf16: "NTFS".encode_utf16().collect(),
                volume_serial: 1,
                volume_observation: None,
                directories: vec![crate::StoredDirectoryIdentityProof {
                    identity,
                    creation_time: 1,
                }],
                remote_protocol: crate::RootRemoteProtocolObservation::Unavailable {
                    windows_error: 1,
                },
                session_encryption: None,
            },
            snapshot,
        });
        let owner = "a".repeat(64);
        let proof = NativeSourceProof {
            version: 1,
            owner_binding: owner.clone(),
            operation_id: "selected".into(),
            route,
            location,
            object: TransferObjectRef {
                domain: "system.local_file_manager".into(),
                object_id: "b".repeat(64),
                version: object_revision(snapshot),
                binding_generation: 1,
            },
        };
        let record = |proof: &NativeSourceProof, kind| StoredNativeSourcePreparation {
            kind,
            selection_digest: selection_digest(&owner, "selected", &proof.route, &proof.location)
                .unwrap(),
            proof: serde_json::to_value(proof).unwrap(),
            created_at: 1,
        };
        let valid = record(&proof, SourcePreparationKind::NativeOwnerSelection);
        assert_eq!(
            decode(&valid, &owner, "selected").unwrap().object,
            proof.object
        );
        assert_eq!(
            decode(&valid, &owner, "other").err(),
            Some(FileError::StorageIntegrity)
        );
        let mut network = proof.clone();
        network.version = 2;
        network.route.prefix = RoutePrefix::Drive { letter: b'Z' };
        let SourceLocation::NativeOwnerSelection(native) = &mut network.location else { unreachable!() };
        native.route = network.route.clone();
        native.network = true;
        native.trusted_source_utf16 = r"\\server\share".encode_utf16().collect();
        native.snapshot.identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 8 };
        native.continuity.version = 2;
        native.continuity.scheme = native.snapshot.identity.scheme_name().into();
        native.continuity.provider = RootWindowsProvider::WindowsLanmanRedirector {
            remote_source_utf16: native.trusted_source_utf16.clone() };
        native.continuity.filesystem_name_utf16.clear();
        native.continuity.volume_serial = 0;
        native.continuity.volume_observation = Some(crate::RootVolumeObservation::Unavailable { windows_error: 50 });
        native.continuity.directories[0].identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 };
        network.object.version = object_revision(native.snapshot);
        assert_eq!(decode(&record(&network, SourcePreparationKind::NativeOwnerSelection), &owner, "selected")
            .unwrap().object, network.object, "honest v2 ID64 with unavailable optional facts is reopen evidence");
        for wrong in [1, 3] {
            let mut changed = network.clone(); changed.version = wrong;
            assert_eq!(decode(&record(&changed, SourcePreparationKind::NativeOwnerSelection), &owner, "selected")
                .err(), Some(FileError::StorageIntegrity), "v2 cannot be relabeled as strict v1 or an unknown version");
        }
        let mut changed = network;
        let SourceLocation::NativeOwnerSelection(native) = &mut changed.location else { unreachable!() };
        native.trusted_source_utf16 = r"\\other\share".encode_utf16().collect();
        assert_eq!(decode(&record(&changed, SourcePreparationKind::NativeOwnerSelection), &owner, "selected")
            .err(), Some(FileError::StorageIntegrity));
        assert_eq!(
            decode(
                &record(&proof, SourcePreparationKind::PublishedBoundSource),
                &owner,
                "selected"
            )
            .err(),
            Some(FileError::StorageIntegrity)
        );
        let mut changed = proof.clone();
        changed.object.binding_generation = 2;
        assert_eq!(
            decode(
                &record(&changed, SourcePreparationKind::NativeOwnerSelection),
                &owner,
                "selected"
            )
            .err(),
            Some(FileError::StorageIntegrity)
        );
        let mut changed = proof;
        changed.object.version = "c".repeat(64);
        assert_eq!(
            decode(
                &record(&changed, SourcePreparationKind::NativeOwnerSelection),
                &owner,
                "selected"
            )
            .err(),
            Some(FileError::StorageIntegrity)
        );
        let mut bad_digest = valid;
        bad_digest.selection_digest = "d".repeat(64);
        assert_eq!(
            decode(&bad_digest, &owner, "selected").err(),
            Some(FileError::StorageIntegrity)
        );
    }
}
