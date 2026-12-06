use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsSourceProvider {
    LocalKernelVolume,
    WindowsLanmanRedirector { remote_source: OsString },
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsContinuityProfile {
    pub scheme: WindowsIdentityScheme,
    pub provider: WindowsSourceProvider,
    pub volume: WindowsApiEvidence<WindowsVolumeEvidence>,
    pub remote_protocol: WindowsApiEvidence<WindowsRemoteProtocolEvidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsDirectoryIdentityProof {
    pub identity: ObjectIdentity,
    pub creation_time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsRootContinuityEvidence {
    pub profile: WindowsContinuityProfile,
    /// Root first, then its actual retained parents, without directory listing.
    pub directories: Vec<WindowsDirectoryIdentityProof>,
}

impl NativeDirectory {
    pub fn identity_scheme(&self) -> WindowsIdentityScheme {
        self.0.scheme
    }

    pub fn continuity_evidence(&self) -> Result<WindowsRootContinuityEvidence, NativeError> {
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.continuity_evidence());
        }
        let before = self.snapshot()?;
        if matches!(self.0.provider, WindowsSourceProvider::LocalKernelVolume) {
            verify_local_kernel_provider(self.strict_file()?)?;
        }
        let evidence = identity_evidence::handle_evidence(self.strict_file()?)?;
        validate_supported_profile(&evidence, self.0.scheme, &self.0.provider)?;
        let mut directories = Vec::new();
        let mut next = Some(self.clone());
        while let Some(directory) = next {
            if directories.len() == 512 {
                return Err(NativeError::LimitExceeded);
            }
            let actual = directory.snapshot()?;
            if !actual.directory || actual.identity.scheme() != self.0.scheme
                || actual.identity.volume() != before.identity.volume() {
                return Err(NativeError::VersionConflict);
            }
            if actual.creation_time <= 0 {
                return Err(NativeError::Unavailable);
            }
            directories.push(WindowsDirectoryIdentityProof {
                identity: actual.identity,
                creation_time: actual.creation_time,
            });
            next = directory.0._parent.clone();
        }
        let after = self.snapshot()?;
        if before.identity != after.identity || before.creation_time != after.creation_time {
            return Err(NativeError::VersionConflict);
        }
        Ok(WindowsRootContinuityEvidence {
            profile: WindowsContinuityProfile {
                scheme: self.0.scheme,
                provider: self.0.provider.clone(),
                volume: evidence.volume,
                remote_protocol: evidence.remote_protocol,
            },
            directories,
        })
    }
}

pub(super) fn choose_connected_scheme(
    evidence: &WindowsHandleIdentityEvidence,
    provider: &WindowsSourceProvider,
    expected: Option<WindowsIdentityScheme>,
) -> Result<WindowsIdentityScheme, NativeError> {
    if matches!(provider, WindowsSourceProvider::WindowsLanmanRedirector { .. }) {
        return Ok(network_profile::qualify_network_handle(evidence, provider, expected)?.identity.scheme());
    }
    if expected == Some(WindowsIdentityScheme::WindowsFileId128) {
        // Legacy ID128 bindings keep their explicit historical evidence scope.
        // A new/full continuity binding separately validates its profile below.
        selected_identity(evidence, WindowsIdentityScheme::WindowsFileId128)?;
        return Ok(WindowsIdentityScheme::WindowsFileId128);
    }
    let scheme = match expected {
        Some(scheme) => scheme,
        None => match evidence.file_id_128 {
            WindowsApiEvidence::Available(_) => WindowsIdentityScheme::WindowsFileId128,
            WindowsApiEvidence::Unavailable {
                windows_error: 1 | 50 | 87,
            } => WindowsIdentityScheme::WindowsFileIndex64,
            WindowsApiEvidence::Unavailable { .. } => return Err(NativeError::Unavailable),
        },
    };
    validate_supported_profile(evidence, scheme, provider)?;
    selected_identity(evidence, scheme)?;
    Ok(scheme)
}

fn verify_local_kernel_provider(file: &File) -> Result<(), NativeError> {
    let mut path = vec![0; 32768];
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    // SAFETY: live held handle and bounded initialized UTF-16 output storage.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            FILE_NAME_OPENED | VOLUME_NAME_NT,
        )
    } as usize;
    if length == 0 || length >= path.len() {
        return Err(NativeError::Unavailable);
    }
    path.truncate(length);
    let prefix: Vec<_> = r"\Device\HarddiskVolume".encode_utf16().collect();
    let tail = path
        .strip_prefix(prefix.as_slice())
        .ok_or(NativeError::UnsupportedIdentityProfile)?;
    let separator = tail
        .iter()
        .position(|value| *value == b'\\' as u16)
        .ok_or(NativeError::UnsupportedIdentityProfile)?;
    if separator == 0
        || !tail[..separator]
            .iter()
            .all(|value| (b'0' as u16..=b'9' as u16).contains(value))
    {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    Ok(())
}

fn validate_supported_profile(
    evidence: &WindowsHandleIdentityEvidence,
    scheme: WindowsIdentityScheme,
    provider: &WindowsSourceProvider,
) -> Result<(), NativeError> {
    if matches!(provider, WindowsSourceProvider::WindowsLanmanRedirector { .. }) {
        network_profile::qualify_network_handle(evidence, provider, Some(scheme))?;
        return Ok(());
    }
    if matches!(provider, WindowsSourceProvider::Unverified) {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    validate_supported_metadata(evidence, scheme)
}

fn validate_supported_metadata(
    evidence: &WindowsHandleIdentityEvidence,
    scheme: WindowsIdentityScheme,
) -> Result<(), NativeError> {
    let volume = match &evidence.volume {
        WindowsApiEvidence::Available(volume) => volume,
        WindowsApiEvidence::Unavailable { .. } => return Err(NativeError::Unavailable),
    };
    let filesystem = volume
        .filesystem_name
        .to_str()
        .ok_or(NativeError::Unavailable)?;
    if !filesystem.eq_ignore_ascii_case("NTFS")
        && !(filesystem.eq_ignore_ascii_case("ReFS")
            && scheme == WindowsIdentityScheme::WindowsFileId128)
    {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    if volume.volume_serial == 0 || evidence.metadata.creation_time <= 0 {
        return Err(NativeError::Unavailable);
    }
    if scheme == WindowsIdentityScheme::WindowsFileIndex64 {
        match evidence.file_index_64 {
            WindowsApiEvidence::Available(ObjectIdentity::WindowsFileIndex64 {
                volume: serial,
                ..
            }) if serial == volume.volume_serial => {}
            _ => return Err(NativeError::Unavailable),
        }
    }
    Ok(())
}

fn selected_identity(
    evidence: &WindowsHandleIdentityEvidence,
    scheme: WindowsIdentityScheme,
) -> Result<ObjectIdentity, NativeError> {
    let result = match scheme {
        WindowsIdentityScheme::WindowsFileId128 => evidence.file_id_128,
        WindowsIdentityScheme::WindowsFileIndex64 => evidence.file_index_64,
    };
    match result {
        WindowsApiEvidence::Available(identity)
            if identity.scheme() == scheme && identity.nonzero() =>
        {
            Ok(identity)
        }
        _ => Err(NativeError::Unavailable),
    }
}

pub(super) fn snapshot_with_scheme(
    file: &File,
    scheme: WindowsIdentityScheme,
) -> Result<ObjectSnapshot, NativeError> {
    if scheme == WindowsIdentityScheme::WindowsFileId128 {
        return snapshot(file);
    }
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Snapshot);
    let evidence = identity_evidence::handle_evidence(file)?;
    // Scheme is fixed by a verified ancestor/provider; metadata is still from
    // this exact held object. A later failed API never selects another width.
    validate_supported_metadata(&evidence, scheme)?;
    let metadata = evidence.metadata;
    Ok(ObjectSnapshot {
        identity: selected_identity(&evidence, scheme)?,
        directory: metadata.directory,
        length: metadata.length,
        creation_time: metadata.creation_time,
        last_write_time: metadata.last_write_time,
        change_time: metadata.change_time,
        attributes: metadata.attributes,
    })
}

pub(super) fn snapshot_with_provider(
    file: &File,
    scheme: WindowsIdentityScheme,
    provider: &WindowsSourceProvider,
) -> Result<ObjectSnapshot, NativeError> {
    if !matches!(provider, WindowsSourceProvider::WindowsLanmanRedirector { .. }) {
        return snapshot_with_scheme(file, scheme);
    }
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Snapshot);
    let (metadata, identity) = identity_evidence::required_identity(file, scheme)?;
    network_profile::qualify_network_identity(identity, metadata, provider, scheme)?;
    Ok(ObjectSnapshot {
        identity,
        directory: metadata.directory,
        length: metadata.length,
        creation_time: metadata.creation_time,
        last_write_time: metadata.last_write_time,
        change_time: metadata.change_time,
        attributes: metadata.attributes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supported_evidence() -> WindowsHandleIdentityEvidence {
        WindowsHandleIdentityEvidence {
            metadata: WindowsObjectMetadata {
                directory: true, length: 0, creation_time: 1, last_write_time: 1,
                change_time: 1, attributes: FILE_ATTRIBUTE_DIRECTORY, number_of_links: 2,
            },
            file_id_128: WindowsApiEvidence::Unavailable { windows_error: ERROR_INVALID_PARAMETER },
            file_index_64: WindowsApiEvidence::Available(ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 }),
            volume: WindowsApiEvidence::Available(WindowsVolumeEvidence {
                filesystem_name: "NTFS".into(), volume_serial: 7, flags: 0, maximum_component_length: 255,
            }),
            remote_protocol: WindowsApiEvidence::Unavailable { windows_error: ERROR_NOACCESS },
        }
    }

    #[test]
    fn new_width_selection_is_explicit_and_fixed_binding_never_downgrades() {
        let provider = WindowsSourceProvider::WindowsLanmanRedirector { remote_source: r"\\fixture\share".into() };
        let mut evidence = supported_evidence();
        assert_eq!(choose_connected_scheme(&evidence, &provider, None), Ok(WindowsIdentityScheme::WindowsFileIndex64));
        assert_eq!(choose_connected_scheme(&evidence, &provider, Some(WindowsIdentityScheme::WindowsFileId128)), Err(NativeError::SourceUnsupported));
        evidence.file_id_128 = WindowsApiEvidence::Unavailable { windows_error: ERROR_ACCESS_DENIED };
        assert_eq!(choose_connected_scheme(&evidence, &provider, None), Err(NativeError::AccessDenied));
        evidence.file_id_128 = WindowsApiEvidence::Available(ObjectIdentity::WindowsFileId128 { volume: 0x100000007, file_id: [1; 16] });
        assert_eq!(choose_connected_scheme(&evidence, &provider, None), Ok(WindowsIdentityScheme::WindowsFileId128));
        assert_eq!(choose_connected_scheme(&evidence, &provider, Some(WindowsIdentityScheme::WindowsFileIndex64)), Ok(WindowsIdentityScheme::WindowsFileIndex64));
        evidence.volume = WindowsApiEvidence::Available(WindowsVolumeEvidence {
            filesystem_name: "ReFS".into(), volume_serial: 7, flags: 0, maximum_component_length: 255,
        });
        assert_eq!(choose_connected_scheme(&evidence, &provider, Some(WindowsIdentityScheme::WindowsFileIndex64)), Ok(WindowsIdentityScheme::WindowsFileIndex64));
        assert_eq!(validate_supported_profile(&evidence, WindowsIdentityScheme::WindowsFileIndex64,
            &WindowsSourceProvider::LocalKernelVolume), Err(NativeError::UnsupportedIdentityProfile));
        assert_eq!(choose_connected_scheme(&evidence, &WindowsSourceProvider::Unverified, None), Err(NativeError::UnsupportedIdentityProfile));
    }

    #[test]
    fn connected_network_profile_preserves_optional_unknowns_without_relaxing_local_roots() {
        let provider = WindowsSourceProvider::WindowsLanmanRedirector { remote_source: r"\\fixture\share".into() };
        let mut evidence = supported_evidence();
        evidence.volume = WindowsApiEvidence::Unavailable { windows_error: ERROR_NOT_SUPPORTED };
        let profile = network_profile::qualify_network_handle(&evidence, &provider, None).unwrap();
        assert_eq!(choose_connected_scheme(&evidence, &provider, None), Ok(WindowsIdentityScheme::WindowsFileIndex64));
        assert_eq!(profile.volume, evidence.volume);
        assert_eq!(profile.remote_protocol, WindowsApiEvidence::Unavailable { windows_error: ERROR_NOACCESS });
        assert_eq!(validate_supported_profile(&evidence, WindowsIdentityScheme::WindowsFileIndex64,
            &WindowsSourceProvider::LocalKernelVolume), Err(NativeError::Unavailable));
        evidence.file_index_64 = WindowsApiEvidence::Unavailable { windows_error: ERROR_BAD_NETPATH };
        assert_eq!(choose_connected_scheme(&evidence, &provider, None), Err(NativeError::SourceUnavailable));
        evidence.file_index_64 = WindowsApiEvidence::Unavailable { windows_error: ERROR_INVALID_PARAMETER };
        assert_eq!(choose_connected_scheme(&evidence, &provider, None), Err(NativeError::SourceUnsupported));
    }
}
