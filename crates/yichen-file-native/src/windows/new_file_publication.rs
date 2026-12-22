use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewFilePublication {
    pub snapshot: ObjectSnapshot,
    pub dacl_sha256: [u8; 32],
    pub parent_dacl_sha256: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DaclEvidence {
    Absent,
    Null { protected: bool },
    Acl { protected: bool, revision: u8, aces: Vec<Vec<u8>> },
}

impl DaclEvidence {
    pub(super) fn sha256(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"yichen.new-file-publication.dacl.v1\0");
        match self {
            Self::Absent => digest.update([0]),
            Self::Null { protected } => digest.update([1, u8::from(*protected)]),
            Self::Acl { protected, revision, aces } => {
                digest.update([2, u8::from(*protected), *revision]);
                digest.update((aces.len() as u32).to_le_bytes());
                for ace in aces { digest.update((ace.len() as u32).to_le_bytes()); digest.update(ace); }
            }
        }
        digest.finalize().into()
    }
}

struct DefaultFileSecurity(*mut c_void);

enum PublicationProfile { LocalDefault, ServerInherited }

impl Drop for DefaultFileSecurity {
    fn drop(&mut self) {
        // SAFETY: this allocation came only from CreatePrivateObjectSecurityEx.
        unsafe { DestroyPrivateObjectSecurity(&self.0); }
    }
}

impl DefaultFileSecurity {
    fn new_local(parent: &LocalAllocation, token: &TokenUserBuffer) -> Result<Self, NativeError> {
        Self::create(parent.0, null_mut(), token._handle.0, SEF_DACL_AUTO_INHERIT, false)
    }

    fn new_server_inherited(parent: &LocalAllocation, stage_owner_group: &LocalAllocation)
        -> Result<Self, NativeError> {
        if dacl_evidence(stage_owner_group.0)?.1 != DaclEvidence::Absent {
            return Err(NativeError::Unavailable);
        }
        // The original stage constructor supplies only a DACL, never an owner
        // or group. These SIDs are therefore read from the server-created stage,
        // not synthesized from this machine's token. No SACL or owner is set.
        let result = Self::create(parent.0, stage_owner_group.0, null_mut(),
            SEF_DACL_AUTO_INHERIT | SEF_AVOID_OWNER_CHECK | SEF_AVOID_PRIVILEGE_CHECK, false)?;
        let (_, evidence) = dacl_evidence(result.0)?;
        if !matches!(&evidence, DaclEvidence::Acl { protected: false, aces, .. }
            if !aces.is_empty() && aces.iter().all(|ace| u32::from(ace[1]) & INHERITED_ACE != 0)) {
            // No inherited server DACL: its creator-token fallback is unknown.
            // Do not substitute the local token, an empty ACL or a NULL ACL.
            return Err(NativeError::Unavailable);
        }
        Ok(result)
    }

    fn create(parent: *mut c_void, creator: *mut c_void, token: HANDLE, flags: u32, directory: bool)
        -> Result<Self, NativeError> {
        let mapping = GENERIC_MAPPING { GenericRead: FILE_GENERIC_READ, GenericWrite: FILE_GENERIC_WRITE,
            GenericExecute: FILE_GENERIC_EXECUTE, GenericAll: FILE_ALL_ACCESS };
        let mut descriptor = null_mut();
        // SAFETY: live immutable descriptors/token and initialized outputs.
        // Avoid flags are only for memory calculation of server SIDs: the later
        // SetSecurityInfo still performs the server's ordinary WRITE_DAC check.
        if unsafe { CreatePrivateObjectSecurityEx(parent, creator, &mut descriptor, null(),
            i32::from(directory), flags, token, &mapping) } == 0 {
            return Err(security_error(unsafe { GetLastError() }));
        }
        let result = Self(descriptor);
        let (_, evidence) = dacl_evidence(result.0)?;
        if !matches!(evidence, DaclEvidence::Acl { protected: false, .. }) {
            // Do not turn an absent/NULL ACL into an accidental Everyone grant.
            return Err(NativeError::Unavailable);
        }
        Ok(result)
    }

    fn apply(&self, file: &File) -> Result<(), NativeError> {
        let (dacl, evidence) = dacl_evidence(self.0)?;
        if !matches!(evidence, DaclEvidence::Acl { protected: false, .. }) || dacl.is_null() {
            return Err(NativeError::Unavailable);
        }
        // SAFETY: only the original newly published stage handle is modified.
        // Its granted WRITE_DAC survives rename. No owner/group/SACL is set.
        let error = unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(), null_mut(), dacl, null()) };
        if error != NO_ERROR { return Err(security_error(error)); }
        Ok(())
    }
}

/// A hidden new tree uses ordinary destination Windows inheritance from its
/// first CREATE. No ACL is copied from the old tree and no child propagation
/// operation is needed when the complete tree is later published.
pub(super) fn create_move_directory(private: &NativeDirectory, parent: &NativeDirectory, name: &str)
    -> Result<(NativeDirectory, [u8; 32]), NativeError> {
    private.require_strict()?; parent.require_strict()?;
    validate_new_name(name)?;
    verify_private(private.strict_file()?)?;
    if !matches!(publication_profile(parent, private)?, PublicationProfile::LocalDefault) {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    let parent_before = parent.snapshot()?;
    let security = read_security(parent.strict_file()?, DACL_SECURITY_INFORMATION)?;
    let (_, parent_dacl) = dacl_evidence(security.0)?;
    let token = current_user()?;
    let defaults = DefaultFileSecurity::create(security.0, null_mut(), token._handle.0, SEF_DACL_AUTO_INHERIT, true)?;
    let (_, expected_dacl) = dacl_evidence(defaults.0)?;
    let current = read_security(parent.strict_file()?, DACL_SECURITY_INFORMATION)?;
    if dacl_evidence(current.0)?.1 != parent_dacl || !same_entity(parent.snapshot()?, parent_before) {
        return Err(NativeError::VersionConflict);
    }
    let file = nt_open_bound(private.0.scheme, Some(private.handle()?),
        &name.encode_utf16().collect::<Vec<_>>(), FILE_CREATE, true, false, false, defaults.0)?;
    (|| {
        let actual = read_security(&file, DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION)?;
        require_same_owner_group(actual.0, defaults.0)?;
        if dacl_evidence(actual.0)?.1 != expected_dacl { return Err(NativeError::Unavailable); }
        Ok((NativeDirectory::from_file(file, Some(private.clone()))?, parent_dacl.sha256()))
    })().map_err(|error| {
        #[cfg(test)]
        eprintln!("move directory CREATE postcheck failed: {error:?}");
        let _ = error;
        NativeError::EffectUncertain
    })
}

pub(super) fn directory_parent_dacl(parent: &NativeDirectory) -> Result<[u8; 32], NativeError> {
    parent.require_strict()?;
    Ok(dacl_evidence(read_security(parent.strict_file()?, DACL_SECURITY_INFORMATION)?.0)?.1.sha256())
}

impl NativeDirectory {
    /// Whether a new control file can be staged here without changing the
    /// access it would have received if created directly in the destination.
    pub fn same_new_file_security(&self, destination: &Self) -> Result<bool, NativeError> {
        require_local_directory_peers(self, destination)?;
        let token = current_user()?;
        let source = local_file_defaults(self, &token)?;
        let target = local_file_defaults(destination, &token)?;
        same_child_security(source.0, target.0)
    }

    pub fn matches_new_file_security(&self, candidate: &NativeFile) -> Result<bool, NativeError> {
        require_local_directory_peers(self, &candidate._parent)?;
        let expected = local_file_defaults(self, &current_user()?)?;
        let actual = read_security(&candidate.file, DACL_SECURITY_INFORMATION
            | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION)?;
        same_child_security(actual.0, expected.0)
    }

    /// Compare the Windows default security of new directories, not the rights
    /// that only apply to their parents. `under_new_child` derives the target
    /// below one ordinary directory that has not been created yet.
    pub fn same_new_directory_security(&self, destination: &Self, under_new_child: bool)
        -> Result<bool, NativeError> {
        require_local_directory_peers(self, destination)?;
        let token = current_user()?;
        let source = local_directory_defaults(self, &token, false)?;
        let destination = local_directory_defaults(destination, &token, under_new_child)?;
        same_child_security(source.0, destination.0)
    }

    /// Read back an empty candidate's actual DACL and owner/group against the
    /// unchanged destination's default; no ACL is applied to a live object.
    pub fn matches_new_directory_security(&self, candidate: &Self) -> Result<bool, NativeError> {
        require_local_directory_peers(self, candidate)?;
        let expected = local_directory_defaults(self, &current_user()?, false)?;
        let actual = read_security(candidate.strict_file()?, DACL_SECURITY_INFORMATION
            | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION)?;
        same_child_security(actual.0, expected.0)
    }
}

fn require_local_directory_peers(left: &NativeDirectory, right: &NativeDirectory) -> Result<(), NativeError> {
    for directory in [left, right] {
        directory.require_strict()?;
        let evidence = directory.continuity_evidence()?;
        if evidence.profile.scheme != WindowsIdentityScheme::WindowsFileId128
            || !matches!(evidence.profile.provider, WindowsSourceProvider::LocalKernelVolume)
            || !matches!(&evidence.profile.volume, WindowsApiEvidence::Available(volume)
                if volume.filesystem_name.to_string_lossy().eq_ignore_ascii_case("NTFS")) {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
    }
    if left.snapshot()?.identity.volume() != right.snapshot()?.identity.volume() {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    Ok(())
}

fn ordinary_child_security(parent: *mut c_void, token: &TokenUserBuffer, directory: bool)
    -> Result<DefaultFileSecurity, NativeError> {
    // NTFS CREATE marks the inherited ACEs even when the parent has not
    // opted into automatic propagation. Flags=0 loses those per-ACE marks.
    let automatic = inheritance_control(parent)? & SE_DACL_AUTO_INHERITED;
    let predicted = DefaultFileSecurity::create(parent, null_mut(), token._handle.0, SEF_DACL_AUTO_INHERIT, directory)?;
    if automatic == 0 {
        // SAFETY: this only edits our private, in-memory prediction. Never
        // change the parent, the on-disk child or the readback comparator.
        if unsafe { SetSecurityDescriptorControl(predicted.0, SE_DACL_AUTO_INHERITED, 0) } == 0 {
            return Err(security_error(unsafe { GetLastError() }));
        }
    }
    if inheritance_control(predicted.0)? != automatic { return Err(NativeError::Unavailable); }
    Ok(predicted)
}

fn local_file_defaults(parent: &NativeDirectory, token: &TokenUserBuffer) -> Result<DefaultFileSecurity, NativeError> {
    let file = parent.strict_file()?;
    let security = read_security(file, DACL_SECURITY_INFORMATION)?;
    if !matches!(dacl_evidence(security.0)?.1, DaclEvidence::Acl { .. }) { return Err(NativeError::Unavailable); }
    let defaults = ordinary_child_security(security.0, token, false)?;
    let after = read_security(file, DACL_SECURITY_INFORMATION)?;
    if !same_directory_dacl(security.0, after.0)? { return Err(NativeError::VersionConflict); }
    Ok(defaults)
}

fn local_directory_defaults(parent: &NativeDirectory, token: &TokenUserBuffer, under_new_child: bool)
    -> Result<DefaultFileSecurity, NativeError> {
    let file = parent.strict_file()?;
    let before = read_security(file, DACL_SECURITY_INFORMATION)?;
    let (_, dacl) = dacl_evidence(before.0)?;
    if !matches!(dacl, DaclEvidence::Acl { .. }) { return Err(NativeError::Unavailable); }
    let defaults = ordinary_child_security(before.0, token, true)?;
    let after = read_security(file, DACL_SECURITY_INFORMATION)?;
    if !same_directory_dacl(before.0, after.0)? { return Err(NativeError::VersionConflict); }
    if under_new_child {
        ordinary_child_security(defaults.0, token, true)
    } else { Ok(defaults) }
}

fn inheritance_control(descriptor: *mut c_void) -> Result<u16, NativeError> {
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: the caller retains the Windows security descriptor for this read.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0
        || control & SE_DACL_AUTO_INHERIT_REQ != 0 { return Err(NativeError::Unavailable); }
    Ok(control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED))
}

fn same_directory_dacl(left: *mut c_void, right: *mut c_void) -> Result<bool, NativeError> {
    Ok(dacl_evidence(left)?.1 == dacl_evidence(right)?.1
        && inheritance_control(left)? == inheritance_control(right)?)
}

fn same_child_security(left: *mut c_void, right: *mut c_void) -> Result<bool, NativeError> {
    Ok(same_directory_dacl(left, right)? && require_same_owner_group(left, right).is_ok())
}

impl NativeFile {
    /// Publish an original private new-file stage, never an existing object.
    /// Local defaults use the process token; qualified SMB uses only inherited
    /// parent ACEs and the original server-created stage owner/group. Existing
    /// moves, overwrites and deliberately private results retain their old API.
    pub fn publish_new_file(&self, parent: &NativeDirectory, name: &str,
        expected_stage: ObjectSnapshot) -> Result<NewFilePublication, NativeError> {
        self.publish_new_file_checked(parent, name, expected_stage, DefaultFileSecurity::apply)
    }

    fn publish_new_file_checked(&self, parent: &NativeDirectory, name: &str,
        expected_stage: ObjectSnapshot,
        apply: impl FnOnce(&DefaultFileSecurity, &File) -> Result<(), NativeError>)
        -> Result<NewFilePublication, NativeError> {
        self.publish_new_file_preflight(parent, name, expected_stage, |_, _| Ok(None), apply)
    }

    pub(super) fn publish_new_file_preserving_source_access(&self, parent: &NativeDirectory, name: &str,
        expected_stage: ObjectSnapshot, source: &NativeFile) -> Result<NewFilePublication, NativeError> {
        self.publish_new_file_preflight(parent, name, expected_stage, |defaults, profile| {
            source._parent.require_strict()?;
            let before = source.snapshot()?;
            let source_security = read_security(&source.file, DACL_SECURITY_INFORMATION
                | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION)?;
            require_same_owner_group(source_security.0, defaults.0)?;
            let (_, source_dacl) = dacl_evidence(source_security.0)?;
            let retained = if source_dacl == dacl_evidence(defaults.0)?.1 {
                None
            } else {
                // Fresh installations put bundled files under the protected
                // current-user-only ACL. Their already-private copies can keep
                // that exact ACL instead of inheriting broader access.
                if !matches!(profile, PublicationProfile::LocalDefault) {
                    return Err(NativeError::VersionConflict);
                }
                let private = owner_only_descriptor()?;
                let stage = read_security(&self.file, DACL_SECURITY_INFORMATION)?;
                if source_dacl != dacl_evidence(private.0)?.1 || source_dacl != dacl_evidence(stage.0)?.1 {
                    return Err(NativeError::VersionConflict);
                }
                Some(source_dacl)
            };
            if source.snapshot()? != before {
                return Err(NativeError::VersionConflict);
            }
            Ok(retained)
        }, DefaultFileSecurity::apply)
    }

    fn publish_new_file_preflight(&self, parent: &NativeDirectory, name: &str,
        expected_stage: ObjectSnapshot,
        preflight: impl FnOnce(&DefaultFileSecurity, &PublicationProfile) -> Result<Option<DaclEvidence>, NativeError>,
        apply: impl FnOnce(&DefaultFileSecurity, &File) -> Result<(), NativeError>)
        -> Result<NewFilePublication, NativeError> {
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=stage_parent_strict result=enter");
        self._parent.require_strict()?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=target_parent_strict result=enter");
        parent.require_strict()?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=publication_name result=enter");
        validate_new_name(name)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=original_stage_kind movable={} stage_provenance={} expected={expected_stage:?}", self.movable, self.private_stage.is_some());
        if !self.movable || self.private_stage.is_none() || expected_stage.directory || expected_stage.creation_time <= 0 {
            return Err(NativeError::UnsafeObject);
        }
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=publication_provider_continuity result=enter");
        let profile = publication_profile(parent, &self._parent)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=stage_parent_control result=enter");
        self._parent.verify_application_control(self._parent.strict_file()?)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=stage_file_control result=enter");
        self._parent.verify_application_control(&self.file)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=read_original_stage_snapshot result=enter");
        let before = self.snapshot()?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=read_original_parent_snapshot result=enter");
        let parent_before = parent.snapshot()?;
        if before != expected_stage {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=original_stage_snapshot expected={expected_stage:?} actual={before:?} result=VersionConflict");
            return Err(NativeError::VersionConflict);
        }
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=original_stage_slot result=enter");
        self.qualify_private_stage(before)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=stage_parent_identity_profile stage={before:?} parent={parent_before:?}");
        if before.identity.scheme() != parent_before.identity.scheme()
            || before.identity.volume() != parent_before.identity.volume() {
            return Err(NativeError::Unavailable);
        }
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=read_original_parent_security result=enter");
        let parent_security = read_security(parent.strict_file()?, DACL_SECURITY_INFORMATION)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=original_parent_dacl result=enter");
        let (_, parent_dacl) = dacl_evidence(parent_security.0)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=read_original_stage_owner_group result=enter");
        let stage_security = read_security(&self.file, OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=inheritance_defaults result=enter");
        let defaults = match profile {
            PublicationProfile::LocalDefault => DefaultFileSecurity::new_local(&parent_security, &current_user()?)?,
            PublicationProfile::ServerInherited => DefaultFileSecurity::new_server_inherited(&parent_security, &stage_security)?,
        };
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=defaults_owner_group result=enter");
        require_same_owner_group(stage_security.0, defaults.0)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=defaults_dacl result=enter");
        let (_, default_dacl) = dacl_evidence(defaults.0)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=read_current_parent_security result=enter");
        let current_parent_security = read_security(parent.strict_file()?, DACL_SECURITY_INFORMATION)?;
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=current_parent_dacl result=enter");
        let current_parent_dacl = dacl_evidence(current_parent_security.0)?.1;
        if current_parent_dacl != parent_dacl {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=current_parent_dacl expected={parent_dacl:?} actual={current_parent_dacl:?} result=VersionConflict");
            return Err(NativeError::VersionConflict);
        }
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=current_parent_entity result=enter");
        let current_parent = parent.snapshot()?;
        if !same_entity(current_parent, parent_before) {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=current_parent_entity expected={parent_before:?} actual={current_parent:?} result=VersionConflict");
            return Err(NativeError::VersionConflict);
        }
        let retained_dacl = preflight(&defaults, &profile)?;
        let retain_private_access = retained_dacl.is_some();
        let expected_dacl = retained_dacl.unwrap_or(default_dacl);
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=current_stage_snapshot result=enter");
        let current_stage = self.snapshot()?;
        if current_stage != before {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=current_stage_snapshot expected={before:?} actual={current_stage:?} result=VersionConflict");
            return Err(NativeError::VersionConflict);
        }
        // The original control-slot ACL stays until this no-replace held-handle
        // rename. Every later failure is an unknown original effect, not a
        // refusal that a caller may replay or use to issue a completed receipt.
        #[cfg(feature = "read-diagnostics")]
        eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=before_rename stage={before:?} parent={parent_before:?} expected_dacl={expected_dacl:?} parent_dacl={parent_dacl:?}");
        if let Err(error) = rename_file_handle(&self.file, parent, name) {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=rename result=error error={error:?}");
            return Err(error);
        }
        #[cfg(feature = "read-diagnostics")]
        let mut effect_phase = "apply_security";
        (|| {
            if !retain_private_access { apply(&defaults, &self.file)?; }
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "read_published_security"; }
            let actual_security = read_security(&self.file, DACL_SECURITY_INFORMATION
                | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION)?;
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "published_owner_group"; }
            require_same_owner_group(actual_security.0, stage_security.0)?;
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "published_dacl"; }
            let actual_dacl = dacl_evidence(actual_security.0)?.1;
            if actual_dacl != expected_dacl {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=published_dacl expected={expected_dacl:?} actual={actual_dacl:?}");
                return Err(NativeError::Unavailable);
            }
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "read_final_parent_security"; }
            let final_parent_security = read_security(parent.strict_file()?, DACL_SECURITY_INFORMATION)?;
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "parent_dacl"; }
            let final_parent_dacl = dacl_evidence(final_parent_security.0)?.1;
            if final_parent_dacl != parent_dacl {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=parent_dacl expected={parent_dacl:?} actual={final_parent_dacl:?}");
                return Err(NativeError::VersionConflict);
            }
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "parent_entity"; }
            let final_parent = parent.snapshot()?;
            if !same_entity(final_parent, parent_before) {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=parent_entity expected={parent_before:?} actual={final_parent:?}");
                return Err(NativeError::VersionConflict);
            }
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "sync"; }
            self.sync()?;
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "read_published_snapshot"; }
            let after = self.snapshot()?;
            #[cfg(feature = "read-diagnostics")]
            { effect_phase = "published_entity_version"; }
            // Qualified SMB may finalize its own delayed write timestamp during
            // publication. The original full stage CAS and exclusive data/DELETE
            // handle stay mandatory; return this actual new version, not a copy
            // of the private-stage version. LocalDefault keeps its old time CAS.
            if !same_entity(after, before) || after.length != before.length
                || after.attributes != before.attributes
                || (matches!(profile, PublicationProfile::LocalDefault) && after.last_write_time != before.last_write_time) {
                #[cfg(feature = "read-diagnostics")]
                eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=published_entity_version expected={before:?} actual={after:?}");
                return Err(NativeError::VersionConflict);
            }
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase=complete result=ok stage={before:?} published={after:?}");
            Ok(NewFilePublication { snapshot: after, dacl_sha256: expected_dacl.sha256(),
                parent_dacl_sha256: parent_dacl.sha256() })
        })().map_err(|error| {
            #[cfg(feature = "read-diagnostics")]
            eprintln!("NATIVE_NEW_FILE_PUBLICATION phase={effect_phase} result=error error={error:?} return=EffectUncertain");
            let _ = error;
            NativeError::EffectUncertain
        })
    }
}

fn publication_profile(parent: &NativeDirectory, stage_parent: &NativeDirectory)
    -> Result<PublicationProfile, NativeError> {
    let profile = match (&parent.0.provider, &stage_parent.0.provider) {
        (WindowsSourceProvider::LocalKernelVolume, WindowsSourceProvider::LocalKernelVolume) => PublicationProfile::LocalDefault,
        (WindowsSourceProvider::WindowsLanmanRedirector { remote_source: left },
            WindowsSourceProvider::WindowsLanmanRedirector { remote_source: right }) if left == right => PublicationProfile::ServerInherited,
        _ => return Err(NativeError::Unavailable),
    };
    // Keep the original qualified NTFS/ReFS and fixed identity-width profiles.
    // Local continuity also verifies the actual held kernel volume route.
    parent.continuity_evidence()?;
    stage_parent.continuity_evidence()?;
    Ok(profile)
}

fn same_entity(actual: ObjectSnapshot, expected: ObjectSnapshot) -> bool {
    actual.identity == expected.identity && actual.creation_time == expected.creation_time
        && actual.directory == expected.directory
}

fn read_security(file: &File, information: u32) -> Result<LocalAllocation, NativeError> {
    let mut descriptor = null_mut();
    // SAFETY: exact retained handle, bounded information flags and owned output.
    let error = unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, information,
        null_mut(), null_mut(), null_mut(), null_mut(), &mut descriptor) };
    let allocation = LocalAllocation(descriptor);
    if error != NO_ERROR { return Err(security_error(error)); }
    if allocation.0.is_null() { return Err(NativeError::Unavailable); }
    Ok(allocation)
}

fn security_error(error: u32) -> NativeError {
    if matches!(error, ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD) { NativeError::AccessDenied }
    else { NativeError::Unavailable }
}

pub(super) fn require_same_owner_group(left: *mut c_void, right: *mut c_void) -> Result<(), NativeError> {
    let mut left_owner = null_mut();
    let mut left_group = null_mut();
    let mut right_owner = null_mut();
    let mut right_group = null_mut();
    let mut defaulted = 0;
    // SAFETY: all descriptors are immutable, live Windows API allocations.
    unsafe {
        if GetSecurityDescriptorOwner(left, &mut left_owner, &mut defaulted) == 0
            || GetSecurityDescriptorGroup(left, &mut left_group, &mut defaulted) == 0
            || GetSecurityDescriptorOwner(right, &mut right_owner, &mut defaulted) == 0
            || GetSecurityDescriptorGroup(right, &mut right_group, &mut defaulted) == 0
            || left_owner.is_null() || left_group.is_null() || right_owner.is_null() || right_group.is_null()
            || IsValidSid(left_owner) == 0 || IsValidSid(left_group) == 0
            || IsValidSid(right_owner) == 0 || IsValidSid(right_group) == 0
            || EqualSid(left_owner, right_owner) == 0 || EqualSid(left_group, right_group) == 0 {
            return Err(NativeError::Unavailable);
        }
    }
    Ok(())
}

pub(super) fn dacl_evidence(descriptor: *mut c_void) -> Result<(*mut ACL, DaclEvidence), NativeError> {
    if descriptor.is_null() || unsafe { IsValidSecurityDescriptor(descriptor) } == 0 {
        return Err(NativeError::Unavailable);
    }
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = null_mut();
    let mut control = 0;
    let mut descriptor_revision = 0;
    // SAFETY: valid immutable descriptor and initialized scalar/pointer outputs.
    unsafe {
        if GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) == 0
            || GetSecurityDescriptorControl(descriptor, &mut control, &mut descriptor_revision) == 0 {
            return Err(NativeError::Unavailable);
        }
    }
    if present == 0 { return Ok((null_mut(), DaclEvidence::Absent)); }
    let protected = control & SE_DACL_PROTECTED != 0;
    if dacl.is_null() { return Ok((dacl, DaclEvidence::Null { protected })); }
    let mut information = ACL_SIZE_INFORMATION::default();
    // SAFETY: ACL originates in the validated Windows descriptor.
    if unsafe { IsValidAcl(dacl) } == 0 || unsafe { GetAclInformation(dacl,
        (&mut information as *mut ACL_SIZE_INFORMATION).cast(), size_of::<ACL_SIZE_INFORMATION>() as u32,
        AclSizeInformation) } == 0 { return Err(NativeError::Unavailable); }
    // SAFETY: IsValidAcl checked the fixed header before it is read.
    let header = unsafe { *dacl };
    if information.AclBytesInUse < size_of::<ACL>() as u32
        || information.AclBytesInUse > u32::from(header.AclSize)
        || information.AceCount != u32::from(header.AceCount) {
        return Err(NativeError::Unavailable);
    }
    let mut aces = Vec::with_capacity(information.AceCount as usize);
    for index in 0..information.AceCount {
        let mut ace = null_mut();
        // SAFETY: checked ACL and bounded index; returned ACE remains in the ACL.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 || ace.is_null() { return Err(NativeError::Unavailable); }
        let offset = (ace as usize).checked_sub(dacl as usize).ok_or(NativeError::Unavailable)?;
        checked_record_end(offset, size_of::<ACE_HEADER>(), information.AclBytesInUse as usize)?;
        // SAFETY: checked fixed ACE header; the byte tail is bounded separately.
        let length = usize::from(unsafe { (*ace.cast::<ACE_HEADER>()).AceSize });
        if length < size_of::<ACE_HEADER>() { return Err(NativeError::Unavailable); }
        checked_record_end(offset, length, information.AclBytesInUse as usize)?;
        // SAFETY: only the validated live ACE bytes, excluding ACL free padding.
        aces.push(unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), length) }.to_owned());
    }
    Ok((dacl, DaclEvidence::Acl { protected, revision: header.AclRevision, aces }))
}

#[cfg(test)]
mod tests;
