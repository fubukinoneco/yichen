use super::*;

/// Application control-slot evidence, not a grant to an Yichen caller.
/// Network ACLs remain the server's ordinary permissions and are not OS-private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePrivateControlSecurity {
    LocalOwnerOnly,
    QualifiedNetworkShareAcl,
}

fn profile(provider: &WindowsSourceProvider) -> Result<NativePrivateControlSecurity, NativeError> {
    match provider {
        WindowsSourceProvider::LocalKernelVolume => Ok(NativePrivateControlSecurity::LocalOwnerOnly),
        WindowsSourceProvider::WindowsLanmanRedirector { remote_source } => {
            let source: Vec<_> = remote_source.encode_wide().collect();
            if source.is_empty() || source.len() >= 32768 || source.contains(&0) {
                return Err(NativeError::UnsupportedIdentityProfile);
            }
            Ok(NativePrivateControlSecurity::QualifiedNetworkShareAcl)
        }
        WindowsSourceProvider::Unverified => Err(NativeError::UnsupportedIdentityProfile),
    }
}

impl NativeDirectory {
    pub(super) fn application_control_descriptor(&self) -> Result<Option<LocalAllocation>, NativeError> {
        self.require_strict()?;
        match profile(&self.0.provider)? {
            NativePrivateControlSecurity::LocalOwnerOnly => Ok(Some(owner_only_descriptor()?)),
            // A NULL creator descriptor asks this already-qualified server to
            // apply its ordinary inherited/default ACL. No local SID is sent.
            NativePrivateControlSecurity::QualifiedNetworkShareAcl => Ok(None),
        }
    }

    pub(super) fn verify_application_control(&self, file: &File)
        -> Result<NativePrivateControlSecurity, NativeError> {
        self.require_strict()?;
        let profile = profile(&self.0.provider)?;
        if profile == NativePrivateControlSecurity::LocalOwnerOnly {
            verify_private(file)?;
        }
        // The provider is retained only by the original qualified directory
        // entry. Network access stays with Windows/NAS; slot/entity and task
        // guards, not an ACL scan or an OS-private assertion, qualify its IO.
        Ok(profile)
    }
}

fn stage_witness(expected: ObjectSnapshot, named: ObjectSnapshot, held: ObjectSnapshot) -> Result<(), NativeError> {
    if expected != named || expected != held { return Err(NativeError::VersionConflict); }
    Ok(())
}

impl NativeFile {
    pub(super) fn qualify_private_stage(&self, expected: ObjectSnapshot) -> Result<(), NativeError> {
        self._parent.require_strict()?;
        let name = self.private_stage.as_ref().ok_or(NativeError::UnsafeObject)?;
        if !self.movable || expected.directory { return Err(NativeError::UnsafeObject); }
        // Relative metadata only. A prior publication/move, same-name new
        // entity or ordinary file capability cannot borrow stage provenance.
        let named = nt_open_with_access(Some(self._parent.handle()?), &existing_name(name)?, FILE_OPEN,
            false, FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())?;
        let actual = snapshot_with_provider(&named, self._parent.0.scheme, &self._parent.0.provider)?;
        stage_witness(expected, actual, self.snapshot()?)
    }
}

impl NativePrivateDirectory {
    pub fn control_security(&self) -> Result<NativePrivateControlSecurity, NativeError> {
        self.0.verify_application_control(self.0.strict_file()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_control_acl_profiles_never_promote_network_permissions_to_local_owner_only() {
        assert_eq!(profile(&WindowsSourceProvider::LocalKernelVolume), Ok(NativePrivateControlSecurity::LocalOwnerOnly));
        let network = WindowsSourceProvider::WindowsLanmanRedirector { remote_source: r"\\server\share".into() };
        assert_eq!(profile(&network), Ok(NativePrivateControlSecurity::QualifiedNetworkShareAcl));
        assert_eq!(profile(&WindowsSourceProvider::Unverified), Err(NativeError::UnsupportedIdentityProfile));
        for remote_source in [OsString::new(), OsString::from_wide(&[b'a' as u16, 0]),
            OsString::from_wide(&vec![b'a' as u16; 32768])] {
            assert_eq!(profile(&WindowsSourceProvider::WindowsLanmanRedirector { remote_source }),
                Err(NativeError::UnsupportedIdentityProfile));
        }
        assert_ne!(NativePrivateControlSecurity::LocalOwnerOnly, NativePrivateControlSecurity::QualifiedNetworkShareAcl);
    }

    #[test]
    fn original_stage_slot_witness_rejects_every_changed_entity_or_version() {
        let original = ObjectSnapshot { identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 },
            directory: false, length: 11, creation_time: 1, last_write_time: 2, change_time: 3, attributes: FILE_ATTRIBUTE_ARCHIVE };
        assert_eq!(stage_witness(original, original, original), Ok(()));
        for changed in [
            ObjectSnapshot { identity: ObjectIdentity::WindowsFileIndex64 { volume: 8, file_index: 9 }, ..original },
            ObjectSnapshot { identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 10 }, ..original },
            ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] }, ..original },
            ObjectSnapshot { directory: true, ..original }, ObjectSnapshot { length: 12, ..original },
            ObjectSnapshot { creation_time: 4, ..original }, ObjectSnapshot { last_write_time: 4, ..original },
            ObjectSnapshot { change_time: 4, ..original }, ObjectSnapshot { attributes: FILE_ATTRIBUTE_READONLY, ..original },
        ] {
            assert_eq!(stage_witness(original, changed, original), Err(NativeError::VersionConflict));
            assert_eq!(stage_witness(original, original, changed), Err(NativeError::VersionConflict));
        }
    }
}
