use super::*;

impl LocalFileTransferSource {
    /// Personal native-copy qualification uses the original held provider
    /// facts. An ID width or a UI root label is never a provider proof.
    pub fn qualify_native_owner_read(&self, object: &TransferObjectRef) -> Result<(), FileError> {
        self.manager.qualify_selected_source_owner(&self.actor)?;
        let local = match &self.location {
            SourceLocation::NativeOwnerSelection(proof) => proof.is_local_kernel_source(),
            SourceLocation::BoundRoot { root, .. } => !root.network
                && root.continuity.as_ref().is_some_and(|proof|
                    matches!(proof.provider, RootWindowsProvider::LocalKernelVolume)),
        };
        let network = match &self.location {
            SourceLocation::NativeOwnerSelection(proof) => proof.is_qualified_network_source(),
            SourceLocation::BoundRoot { root, .. } => root.network && validate_root_continuity(root).is_ok()
                && root.continuity.as_ref().is_some_and(|proof| proof.version == 2),
        };
        let snapshot: StoredSnapshot = self.file.snapshot()?.into();
        require_native_owner_profile(local, network, snapshot.identity)?;
        self.qualify_current_read(object)
    }

    /// Current Download qualification only. It reads no body, accepts no task,
    /// resumes no task, and retains the held object's original proof/version.
    pub fn qualify_current_read(&self, object: &TransferObjectRef) -> Result<(), FileError> {
        if object != &self.object { return Err(FileError::Conflict); }
        if let SourceLocation::NativeOwnerSelection(proof) = &self.location {
            return self.manager.check_selected_source_held(&self.actor, proof, &self.file,
                self.selection_ancestors.as_ref().ok_or(FileError::StorageIntegrity)?);
        }
        let (captured, entry) = self.location.bound()?;
        let root = self.manager.root(&captured.root_id)?;
        if root.security_generation != captured.security_generation || root.identity != captured.identity {
            return Err(FileError::StaleReference);
        }
        self.manager.check_published(&self.actor, &root)?;
        let target = self.manager.target(&root, entry);
        let stamp = self.manager.authorization.authorize(&self.actor, &target, ServerFileAction::Download)?;
        let actual: StoredSnapshot = self.file.snapshot()?.into();
        if actual != entry.snapshot { return Err(FileError::StaleReference); }
        self.manager.check_public_held_entity(&self.actor, &root, entry, actual)?;
        self.manager.check_directory_bindings(&self.actor, entry)?;
        if self.manager.authorization.authorize(&self.actor, &target, ServerFileAction::Download)? != stamp {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

fn require_native_owner_profile(local_kernel: bool, qualified_network_v2: bool, identity: StoredIdentity) -> Result<(), FileError> {
    let nonzero = match identity {
        StoredIdentity::WindowsFileId128 { volume, file_id } => volume != 0 && file_id != [0; 16],
        StoredIdentity::WindowsFileIndex64 { volume, file_index } => volume != 0 && file_index != 0,
    };
    if nonzero && ((local_kernel && matches!(identity, StoredIdentity::WindowsFileId128 { .. }))
        || (!local_kernel && qualified_network_v2)) { Ok(()) }
    else { Err(FileError::SourceUnsupported) }
}

impl LocalFileTransferSink {
    /// Ticket qualification at the original live write phase. Manual pause and
    /// Resume are still interpreted by the original guard, never changed here.
    pub fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging_id: &str,
        context: &AuthenticatedTransferContext) -> Result<(), FileError> {
        self.check(descriptor, staging_id)?;
        self.check_context(context)?;
        self.check_source(descriptor, AuthorizationPoint::WriteStaging)?;
        self.check_unpublished_stage()?;
        self.check(descriptor, staging_id)?;
        self.check_source(descriptor, AuthorizationPoint::WriteStaging)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> TrustedFileActor {
        TrustedFileActor::LocalOwner { owner_id: "owner".into(), personal_workspace_id: "personal".into(), device_id: "device".into() }
    }
    fn receiver(actor: TransferActor, source: &str) -> DownloadReceiverBinding {
        DownloadReceiverBinding { actor, source_id: source.into() }
    }

    #[test]
    fn personal_download_receiver_requires_exact_local_caller_owner_device_and_personal_source() {
        let local = TransferActor::LocalCaller { caller_id: "owner".into(), device_id: "device".into() };
        let binding = receiver(local.clone(), "personal");
        binding.check_device(&owner()).unwrap();
        let object = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "object".into(),
            version: "version".into(), binding_generation: 1 };
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "personal".into(), transfer_id: "task".into(), idempotency_key: "operation".into() },
            direction: TransferDirection::Download, source: object.clone(), sink: object, total_bytes: 7,
            chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        let context = AuthenticatedTransferContext { source_id: "personal".into(), actor: local,
            session_binding: "epoch".into(), connection_epoch: 1 };
        binding.check(&descriptor, &context).unwrap();
        for actor in [
            TransferActor::LocalCaller { caller_id: "other-owner".into(), device_id: "device".into() },
            TransferActor::LocalCaller { caller_id: "owner".into(), device_id: "other-device".into() },
            TransferActor::TrustedDevice { owner_id: "owner".into(), device_id: "device".into() },
        ] {
            assert_eq!(receiver(actor, "personal").check_device(&owner()), Err(FileError::Denied));
        }
        assert_eq!(receiver(context.actor.clone(), "another-source").check_device(&owner()), Err(FileError::Denied));
        let mut changed = context.clone(); changed.actor = TransferActor::ServerMember { member_id: "owner".into(), device_id: "device".into() };
        assert_eq!(binding.check(&descriptor, &changed), Err(FileError::Denied));
        changed = context.clone(); changed.source_id = "another-source".into();
        assert_eq!(binding.check(&descriptor, &changed), Err(FileError::Denied));
        let mut changed = descriptor.clone(); changed.direction = TransferDirection::Upload;
        assert_eq!(binding.check(&changed, &context), Err(FileError::Denied));
        let member = receiver(TransferActor::ServerMember { member_id: "owner".into(), device_id: "device".into() }, "actual-server");
        member.check_device(&owner()).unwrap();
        assert_ne!(member, binding, "the existing same-device remote receiver remains a distinct member source");
    }

    #[test]
    fn native_personal_copy_keeps_local_strict_profile_and_requires_qualified_network_v2() {
        let id128 = StoredIdentity::WindowsFileId128 { volume: 7, file_id: [1; 16] };
        let id64 = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 1 };
        assert_eq!(require_native_owner_profile(true, false, id128), Ok(()));
        assert_eq!(require_native_owner_profile(false, false, id128), Err(FileError::SourceUnsupported));
        assert_eq!(require_native_owner_profile(false, false, id64), Err(FileError::SourceUnsupported));
        assert_eq!(require_native_owner_profile(true, false, id64), Err(FileError::SourceUnsupported));
        assert_eq!(require_native_owner_profile(false, true, id64), Ok(()));
        assert_eq!(require_native_owner_profile(false, true, id128), Ok(()));
        assert_eq!(require_native_owner_profile(false, true,
            StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 0 }), Err(FileError::SourceUnsupported));
    }
}
