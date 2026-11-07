use super::*;

/// Qualified identity from an already-held, mapped Windows network object.
/// Optional API observations are not physical-server or persistent-ID proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetworkHandleProfile {
    pub identity: WindowsFileIdentity,
    pub metadata: WindowsObjectMetadata,
    pub volume: WindowsApiEvidence<WindowsVolumeEvidence>,
    pub remote_protocol: WindowsApiEvidence<WindowsRemoteProtocolEvidence>,
}

/// Input must come from the existing safe handle-evidence query. The caller
/// retains mapping/ancestor checks and any expected entity/birth comparison.
pub(super) fn qualify_network_handle(
    evidence: &WindowsHandleIdentityEvidence,
    provider: &WindowsSourceProvider,
    expected: Option<WindowsIdentityScheme>,
) -> Result<NetworkHandleProfile, NativeError> {
    match provider {
        WindowsSourceProvider::WindowsLanmanRedirector { remote_source }
            if !remote_source.is_empty() => {}
        _ => return Err(NativeError::UnsupportedIdentityProfile),
    }
    let scheme = match expected {
        Some(scheme) => scheme,
        None => match evidence.file_id_128 {
            WindowsApiEvidence::Available(_) => WindowsIdentityScheme::WindowsFileId128,
            WindowsApiEvidence::Unavailable {
                windows_error: 1 | 50 | 87,
            } => WindowsIdentityScheme::WindowsFileIndex64,
            WindowsApiEvidence::Unavailable { windows_error } => return Err(required_identity_error(windows_error)),
        },
    };
    let selected = match scheme {
        WindowsIdentityScheme::WindowsFileId128 => evidence.file_id_128,
        WindowsIdentityScheme::WindowsFileIndex64 => evidence.file_index_64,
    };
    let identity = match selected {
        WindowsApiEvidence::Available(identity) => identity,
        WindowsApiEvidence::Unavailable { windows_error } => return Err(required_identity_error(windows_error)),
    };
    qualify_network_identity(identity, evidence.metadata, provider, scheme)?;

    Ok(NetworkHandleProfile {
        identity,
        metadata: evidence.metadata,
        volume: evidence.volume.clone(),
        remote_protocol: evidence.remote_protocol,
    })
}

pub(super) fn required_identity_error(windows_error: u32) -> NativeError {
    match windows_error {
        ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER => NativeError::SourceUnsupported,
        ERROR_ACCESS_DENIED => NativeError::AccessDenied,
        ERROR_BAD_NETPATH | ERROR_NETNAME_DELETED | ERROR_BAD_NET_NAME
        | ERROR_CONNECTION_UNAVAIL | ERROR_NETWORK_UNREACHABLE | ERROR_HOST_UNREACHABLE
        | ERROR_NOT_CONNECTED => NativeError::SourceUnavailable,
        _ => NativeError::Unavailable,
    }
}

/// The read hot path queries only required facts from the fixed-width handle.
/// It does not synthesize unavailable observations for APIs it never called.
pub(super) fn qualify_network_identity(
    identity: WindowsFileIdentity,
    metadata: WindowsObjectMetadata,
    provider: &WindowsSourceProvider,
    scheme: WindowsIdentityScheme,
) -> Result<(), NativeError> {
    match provider {
        WindowsSourceProvider::WindowsLanmanRedirector { remote_source }
            if !remote_source.is_empty() => {}
        _ => return Err(NativeError::UnsupportedIdentityProfile),
    }
    if metadata.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (!metadata.directory && metadata.number_of_links != 1)
    {
        return Err(NativeError::UnsafeObject);
    }
    if metadata.creation_time <= 0 || !valid_identity(identity, scheme) {
        return Err(NativeError::Unavailable);
    }
    Ok(())
}

fn valid_identity(identity: WindowsFileIdentity, scheme: WindowsIdentityScheme) -> bool {
    match (scheme, identity) {
        (
            WindowsIdentityScheme::WindowsFileId128,
            WindowsFileIdentity::WindowsFileId128 { volume, file_id },
        ) => volume != 0 && file_id != [0; 16],
        (
            WindowsIdentityScheme::WindowsFileIndex64,
            WindowsFileIdentity::WindowsFileIndex64 { volume, file_index },
        ) => volume != 0 && file_index != 0,
        _ => false,
    }
}
