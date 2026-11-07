use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsApiEvidence<T> {
    Available(T),
    Unavailable { windows_error: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsObjectMetadata {
    pub directory: bool,
    pub length: u64,
    pub creation_time: i64,
    pub last_write_time: i64,
    pub change_time: i64,
    pub attributes: u32,
    pub number_of_links: u32,
}

/// A filesystem's reported name/capabilities, not a persistent-ID guarantee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsVolumeEvidence {
    pub filesystem_name: OsString,
    pub volume_serial: u32,
    pub flags: u32,
    pub maximum_component_length: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsRemoteProtocolEvidence {
    pub protocol: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub revision: u16,
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsHandleIdentityEvidence {
    pub metadata: WindowsObjectMetadata,
    pub file_id_128: WindowsApiEvidence<WindowsFileIdentity>,
    pub file_index_64: WindowsApiEvidence<WindowsFileIdentity>,
    pub volume: WindowsApiEvidence<WindowsVolumeEvidence>,
    pub remote_protocol: WindowsApiEvidence<WindowsRemoteProtocolEvidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsRouteKind {
    ObservedLanmanRedirector,
    OtherObservedDeviceRoute,
}

/// Owner-selected, exact-root, metadata-only evidence. It grants no filesystem
/// operation and does not prove a pinned ancestor chain or restart authority.
pub struct NativeConnectedRootIdentityEvidence {
    file: File,
    mapping: ConnectedDriveMapping,
    initial: WindowsObjectMetadata,
    route_kind: WindowsRouteKind,
}

impl NativeConnectedRootIdentityEvidence {
    pub fn open_exact_connected(source: &ConnectedRoot) -> Result<Self, NativeError> {
        if !source.network || !source.path.is_absolute() {
            return Err(NativeError::InvalidName);
        }
        let mut components = source.path.components();
        let letter = match components.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter.to_ascii_uppercase(),
                _ => return Err(NativeError::InvalidName),
            },
            _ => return Err(NativeError::InvalidName),
        };
        let mapping = ConnectedDriveMapping::query(letter)?;
        if mapping.remote != source.source {
            return Err(NativeError::VersionConflict);
        }
        let mut route = mapping.native_route.clone();
        let mut child_count = 0;
        for component in components {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    child_count += 1;
                    if child_count > 128 {
                        return Err(NativeError::LimitExceeded);
                    }
                    route.push(b'\\' as u16);
                    route.extend(existing_name(name)?);
                }
                _ => return Err(NativeError::InvalidName),
            }
        }
        if child_count == 0 {
            return Err(NativeError::InvalidName);
        }
        mapping.unchanged()?;
        let file = nt_open_fixed_handle(None, &route, FILE_OPEN, true, false, false, null_mut())?;
        let initial = safe_metadata(&file)?;
        if !initial.directory {
            return Err(NativeError::UnsafeObject);
        }
        mapping.unchanged()?;
        let lanman_prefix: Vec<_> = r"\Device\Mup\;LanmanRedirector\".encode_utf16().collect();
        let route_kind = if mapping.native_route.starts_with(&lanman_prefix) {
            WindowsRouteKind::ObservedLanmanRedirector
        } else {
            WindowsRouteKind::OtherObservedDeviceRoute
        };
        Ok(Self {
            file,
            mapping,
            initial,
            route_kind,
        })
    }

    pub fn route_kind(&self) -> WindowsRouteKind {
        self.route_kind
    }

    pub fn snapshot(&self) -> Result<WindowsHandleIdentityEvidence, NativeError> {
        self.mapping.unchanged()?;
        let evidence = handle_evidence(&self.file)?;
        if !evidence.metadata.directory
            || evidence.metadata.creation_time != self.initial.creation_time
        {
            return Err(NativeError::VersionConflict);
        }
        self.mapping.unchanged()?;
        Ok(evidence)
    }
}

impl NativeDirectory {
    /// Queries the strict object, or a browse route's short command pin. This is
    /// metadata evidence, not a cold-path authorization port or an idle handle.
    pub fn identity_evidence(&self) -> Result<WindowsHandleIdentityEvidence, NativeError> {
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.identity_evidence());
        }
        handle_evidence(self.strict_file()?)
    }
}

fn safe_metadata(file: &File) -> Result<WindowsObjectMetadata, NativeError> {
    let mut standard = FILE_STANDARD_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: correctly sized initialized outputs and a live owned file handle.
    unsafe {
        for (class, pointer, length) in [
            (
                FileStandardInfo,
                (&mut standard as *mut FILE_STANDARD_INFO).cast(),
                size_of::<FILE_STANDARD_INFO>(),
            ),
            (
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>(),
            ),
        ] {
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
            if GetFileInformationByHandleEx(file.as_raw_handle(), class, pointer, length as u32)
                == 0
            {
                return Err(query_error(GetLastError()));
            }
        }
    }
    if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || standard.DeletePending
        || (!standard.Directory && standard.NumberOfLinks != 1)
    {
        return Err(NativeError::UnsafeObject);
    }
    Ok(WindowsObjectMetadata {
        directory: standard.Directory,
        length: u64::try_from(standard.EndOfFile).map_err(|_| NativeError::UnsafeObject)?,
        creation_time: basic.CreationTime,
        last_write_time: basic.LastWriteTime,
        change_time: basic.ChangeTime,
        attributes: basic.FileAttributes,
        number_of_links: standard.NumberOfLinks,
    })
}

pub(super) fn query_error(windows_error: u32) -> NativeError {
    match windows_error {
        ERROR_ACCESS_DENIED => NativeError::AccessDenied,
        ERROR_BAD_NETPATH | ERROR_NETNAME_DELETED | ERROR_BAD_NET_NAME
        | ERROR_CONNECTION_UNAVAIL | ERROR_NETWORK_UNREACHABLE | ERROR_HOST_UNREACHABLE
        | ERROR_NOT_CONNECTED => NativeError::SourceUnavailable,
        _ => NativeError::Unavailable,
    }
}

fn index64_identity(
    index: &BY_HANDLE_FILE_INFORMATION,
    metadata: WindowsObjectMetadata,
) -> Result<WindowsFileIdentity, NativeError> {
    if index.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || index.dwFileAttributes != metadata.attributes
        || index.nNumberOfLinks != metadata.number_of_links
        || ((u64::from(index.ftCreationTime.dwHighDateTime) << 32)
            | u64::from(index.ftCreationTime.dwLowDateTime)) != metadata.creation_time as u64
    {
        return Err(NativeError::VersionConflict);
    }
    Ok(WindowsFileIdentity::WindowsFileIndex64 {
        volume: index.dwVolumeSerialNumber,
        file_index: (u64::from(index.nFileIndexHigh) << 32) | u64::from(index.nFileIndexLow),
    })
}

/// Fixed-width required facts only; root/profile diagnostics are queried elsewhere.
pub(super) fn required_identity(
    file: &File,
    scheme: WindowsIdentityScheme,
) -> Result<(WindowsObjectMetadata, WindowsFileIdentity), NativeError> {
    let metadata = safe_metadata(file)?;
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    let identity = match scheme {
        WindowsIdentityScheme::WindowsFileId128 => {
            let mut id = FILE_ID_INFO::default();
            // SAFETY: live held file, initialized typed output and its exact byte size.
            if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo,
                (&mut id as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>() as u32) } == 0 {
                return Err(network_profile::required_identity_error(unsafe { GetLastError() }));
            }
            WindowsFileIdentity::WindowsFileId128 {
                volume: id.VolumeSerialNumber, file_id: id.FileId.Identifier,
            }
        }
        WindowsIdentityScheme::WindowsFileIndex64 => {
            let mut index = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: initialized SDK-compatible output and the same live held file.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut index) } == 0 {
                return Err(network_profile::required_identity_error(unsafe { GetLastError() }));
            }
            index64_identity(&index, metadata)?
        }
    };
    if safe_metadata(file)? != metadata {
        return Err(NativeError::VersionConflict);
    }
    Ok((metadata, identity))
}

pub(super) fn remote_protocol_buffer() -> FILE_REMOTE_PROTOCOL_INFO {
    FILE_REMOTE_PROTOCOL_INFO {
        StructureVersion: 2,
        StructureSize: size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u16,
        ..Default::default()
    }
}

pub(super) fn handle_evidence(file: &File) -> Result<WindowsHandleIdentityEvidence, NativeError> {
    let metadata = safe_metadata(file)?;
    let mut id128 = FILE_ID_INFO::default();
    let mut index64 = BY_HANDLE_FILE_INFORMATION::default();
    let mut remote = remote_protocol_buffer();
    let mut serial = 0;
    let mut maximum_component_length = 0;
    let mut flags = 0;
    let mut filesystem = [0u16; 256];
    // SAFETY: every output is initialized and correctly sized. Queries use the
    // same live handle, never a parent path, filename resolution or enumeration.
    let (file_id_128, file_index_64, volume, remote_protocol) = unsafe {
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        let file_id_128 = if GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut id128 as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        ) == 0
        {
            WindowsApiEvidence::Unavailable {
                windows_error: GetLastError(),
            }
        } else {
            WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileId128 {
                volume: id128.VolumeSerialNumber,
                file_id: id128.FileId.Identifier,
            })
        };
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        let file_index_64 = if GetFileInformationByHandle(file.as_raw_handle(), &mut index64) == 0 {
            WindowsApiEvidence::Unavailable {
                windows_error: GetLastError(),
            }
        } else {
            WindowsApiEvidence::Available(index64_identity(&index64, metadata)?)
        };
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        let volume = if GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            &mut serial,
            &mut maximum_component_length,
            &mut flags,
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        ) == 0
        {
            WindowsApiEvidence::Unavailable {
                windows_error: GetLastError(),
            }
        } else {
            let end = filesystem
                .iter()
                .position(|value| *value == 0)
                .ok_or(NativeError::LimitExceeded)?;
            WindowsApiEvidence::Available(WindowsVolumeEvidence {
                filesystem_name: OsString::from_wide(&filesystem[..end]),
                volume_serial: serial,
                flags,
                maximum_component_length,
            })
        };
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        let remote_protocol = if GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileRemoteProtocolInfo,
            (&mut remote as *mut FILE_REMOTE_PROTOCOL_INFO).cast(),
            size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u32,
        ) == 0
        {
            WindowsApiEvidence::Unavailable {
                windows_error: GetLastError(),
            }
        } else {
            WindowsApiEvidence::Available(WindowsRemoteProtocolEvidence {
                protocol: remote.Protocol,
                major_version: remote.ProtocolMajorVersion,
                minor_version: remote.ProtocolMinorVersion,
                revision: remote.ProtocolRevision,
                flags: remote.Flags,
            })
        };
        (file_id_128, file_index_64, volume, remote_protocol)
    };
    if safe_metadata(file)? != metadata {
        return Err(NativeError::VersionConflict);
    }
    Ok(WindowsHandleIdentityEvidence {
        metadata,
        file_id_128,
        file_index_64,
        volume,
        remote_protocol,
    })
}

#[cfg(test)]
#[path = "identity_evidence_tests.rs"]
mod tests;
