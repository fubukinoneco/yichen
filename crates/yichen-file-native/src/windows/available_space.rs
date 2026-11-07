//! Read-only caller capacity from an already-held directory. This observation
//! grants no path authority and is not an allocation or a physical-pool ID.
use super::*;

const PATH_UNITS: usize = 32768;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowsCapacityNamespace {
    /// A held local GUID prefix when available, otherwise its observed DOS
    /// volume prefix. Different mount aliases may remain separate budgets.
    LocalVolume { namespace_utf16: Vec<u16> },
    /// The original mapping/share namespace, not a server GUID or DFS target.
    NetworkShare { source_utf16: Vec<u16> },
}

impl WindowsCapacityNamespace {
    pub fn validate(&self) -> bool {
        let units = match self {
            Self::LocalVolume { namespace_utf16 } => namespace_utf16,
            Self::NetworkShare { source_utf16 } => source_utf16,
        };
        if units.is_empty() || units.len() >= PATH_UNITS || units.contains(&0) { return false; }
        match self {
            Self::LocalVolume { namespace_utf16 } => {
                if namespace_utf16.len() == 2 && namespace_utf16[1] == u16::from(b':') {
                    return (u16::from(b'a')..=u16::from(b'z')).contains(&namespace_utf16[0]);
                }
                let raw = [u16::from(b'\\'), u16::from(b'\\'), u16::from(b'?'), u16::from(b'\\')]
                    .into_iter().chain(namespace_utf16.iter().copied())
                    .chain(std::iter::once(u16::from(b'\\'))).collect::<Vec<_>>();
                // Reparse that exact volume prefix, not an arbitrary directory.
                guid_namespace(&raw).ok().as_ref() == Some(self)
            }
            Self::NetworkShare { source_utf16 } => {
                share_namespace(&OsString::from_wide(source_utf16)).ok().as_ref() == Some(source_utf16)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsAvailableSpace {
    pub directory: WindowsDirectoryIdentityProof,
    pub volume_serial: u64,
    pub namespace: WindowsCapacityNamespace,
    pub available_to_caller: u64,
}

impl NativeDirectory {
    /// Run in the original bounded read worker. No owner/core/slot lock may be
    /// held over this call; a slow provider uses that worker's read deadline.
    pub fn available_to_caller_space(&self) -> Result<WindowsAvailableSpace, NativeError> {
        self.require_strict()?;
        let before = self.snapshot()?;
        if !before.directory || before.creation_time <= 0 || before.identity.volume() == 0 {
            return Err(NativeError::UnsafeObject);
        }
        let (path, flags, namespace) = observation_path(self.strict_file()?, &self.0.provider)?;
        if !namespace.validate() { return Err(NativeError::Unavailable); }
        let query = directory_query_path(&path)?;
        let mut available = 0u64;
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        // SAFETY: a bounded terminated directory name and valid u64 output;
        // unused documented optional outputs are null. No effect is requested.
        let ok = unsafe {
            GetDiskFreeSpaceExW(query.as_ptr(), &mut available, null_mut(), null_mut())
        };
        if ok == 0 {
            return Err(last_read_error());
        }
        let after = self.snapshot()?;
        if !after.directory || before.identity != after.identity
            || before.creation_time != after.creation_time
            || opened_directory_path(self.strict_file()?, flags)? != path
        {
            return Err(NativeError::VersionConflict);
        }
        Ok(WindowsAvailableSpace {
            directory: WindowsDirectoryIdentityProof {
                identity: before.identity, creation_time: before.creation_time,
            },
            volume_serial: before.identity.volume(), namespace,
            available_to_caller: available,
        })
    }
}

fn observation_path(file: &File, provider: &WindowsSourceProvider)
    -> Result<(Vec<u16>, u32, WindowsCapacityNamespace), NativeError> {
    match opened_directory_path(file, VOLUME_NAME_DOS) {
        Ok(dos) => {
            let namespace = dos_namespace(provider, &dos)?;
            if matches!(namespace, WindowsCapacityNamespace::LocalVolume { .. }) {
                if let Ok(guid) = opened_directory_path(file, VOLUME_NAME_GUID) {
                    if let Ok(namespace) = guid_namespace(&guid) {
                        return Ok((guid, VOLUME_NAME_GUID, namespace));
                    }
                }
            }
            Ok((dos, VOLUME_NAME_DOS, namespace))
        }
        Err(error) => {
            if !matches!(provider, WindowsSourceProvider::LocalKernelVolume) {
                return Err(error);
            }
            // A local volume need not have a drive letter. This is the same
            // held directory in another normal Win32 spelling, not a new root.
            let guid = opened_directory_path(file, VOLUME_NAME_GUID)?;
            let namespace = guid_namespace(&guid)?;
            Ok((guid, VOLUME_NAME_GUID, namespace))
        }
    }
}

fn opened_directory_path(file: &File, volume_flags: u32) -> Result<Vec<u16>, NativeError> {
    let mut raw = vec![0u16; PATH_UNITS];
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    // SAFETY: live retained handle and initialized bounded UTF-16 output.
    let length = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), raw.as_mut_ptr(), raw.len() as u32,
            FILE_NAME_OPENED | volume_flags)
    } as usize;
    if length == 0 { return Err(last_read_error()); }
    if length >= raw.len() { return Err(NativeError::LimitExceeded); }
    raw.truncate(length);
    if raw.contains(&0) { return Err(NativeError::Unavailable); }
    Ok(raw)
}

fn dos_namespace(provider: &WindowsSourceProvider, raw: &[u16])
    -> Result<WindowsCapacityNamespace, NativeError> {
    let path = PathBuf::from(OsString::from_wide(raw));
    if !path.is_absolute() { return Err(NativeError::Unavailable); }
    // Prefer the original bound mapping. Its spelling is a correlation scope,
    // never a claim that an alias/DFS source is a globally unique physical pool.
    if let WindowsSourceProvider::WindowsLanmanRedirector { remote_source } = provider {
        return Ok(WindowsCapacityNamespace::NetworkShare { source_utf16: share_namespace(remote_source)? });
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(NativeError::Unavailable);
    };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => Ok(WindowsCapacityNamespace::NetworkShare {
            source_utf16: share_namespace(path.as_os_str())?,
        }),
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)
            if matches!(provider, WindowsSourceProvider::LocalKernelVolume) => Ok(WindowsCapacityNamespace::LocalVolume {
            namespace_utf16: vec![u16::from(letter.to_ascii_lowercase()), u16::from(b':')],
        }),
        _ => Err(NativeError::Unavailable),
    }
}

fn guid_namespace(raw: &[u16]) -> Result<WindowsCapacityNamespace, NativeError> {
    let path = PathBuf::from(OsString::from_wide(raw));
    if !path.is_absolute() { return Err(NativeError::Unavailable); }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(NativeError::Unavailable);
    };
    let Prefix::Verbatim(volume) = prefix.kind() else { return Err(NativeError::Unavailable); };
    let value = volume.to_str().ok_or(NativeError::Unavailable)?;
    let Some(guid) = value.strip_prefix("Volume{").or_else(|| value.strip_prefix("volume{"))
        .and_then(|value| value.strip_suffix('}')) else {
        return Err(NativeError::Unavailable);
    };
    if guid.len() != 36 || !guid.bytes().enumerate().all(|(position, value)| {
        if matches!(position, 8 | 13 | 18 | 23) { value == b'-' } else { value.is_ascii_hexdigit() }
    }) {
        return Err(NativeError::Unavailable);
    }
    Ok(WindowsCapacityNamespace::LocalVolume { namespace_utf16: ascii_fold(volume.encode_wide()) })
}

fn share_namespace(source: &OsStr) -> Result<Vec<u16>, NativeError> {
    let path = Path::new(source);
    let Some(Component::Prefix(prefix)) = path.components().next() else { return Err(NativeError::Unavailable); };
    let (server, share) = match prefix.kind() {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => (server, share),
        _ => return Err(NativeError::Unavailable),
    };
    if server.is_empty() || share.is_empty() { return Err(NativeError::Unavailable); }
    let source = [u16::from(b'\\'), u16::from(b'\\')].into_iter()
        .chain(server.encode_wide()).chain(std::iter::once(u16::from(b'\\'))).chain(share.encode_wide());
    let source = ascii_fold(source);
    if source.len() >= PATH_UNITS || source.contains(&0) { return Err(NativeError::Unavailable); }
    Ok(source)
}

fn ascii_fold(source: impl IntoIterator<Item = u16>) -> Vec<u16> {
    source.into_iter().map(|unit| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) { unit + u16::from(b'a' - b'A') } else { unit }
    }).collect()
}

fn directory_query_path(raw: &[u16]) -> Result<Vec<u16>, NativeError> {
    if raw.is_empty() || raw.contains(&0) { return Err(NativeError::Unavailable); }
    let mut terminated = raw.to_vec();
    if terminated.last() != Some(&u16::from(b'\\')) { terminated.push(u16::from(b'\\')); }
    if terminated.len() >= PATH_UNITS { return Err(NativeError::LimitExceeded); }
    terminated.push(0);
    Ok(terminated)
}

fn last_read_error() -> NativeError {
    // SAFETY: immediately follows the failed read API; no intervening OS call.
    match unsafe { GetLastError() } {
        ERROR_ACCESS_DENIED => NativeError::AccessDenied,
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => NativeError::NotFound,
        _ => NativeError::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(value: &str) -> Vec<u16> { value.encode_utf16().collect() }

    #[test]
    fn same_share_private_roots_and_known_mapping_use_one_observed_namespace() {
        let first = dos_namespace(&WindowsSourceProvider::Unverified, &raw(r"\\?\UNC\SERVER\Share\one\private")).unwrap();
        let second = dos_namespace(&WindowsSourceProvider::Unverified, &raw(r"\\?\UNC\server\share\two\private")).unwrap();
        let mapped = dos_namespace(&WindowsSourceProvider::WindowsLanmanRedirector {
            remote_source: r"\\SERVER\Share\selected-subdirectory".into(),
        }, &raw(r"\\?\Z:\three\private")).unwrap();
        assert_eq!(first, second);
        assert_eq!(first, mapped);
        assert_ne!(first, dos_namespace(&WindowsSourceProvider::Unverified,
            &raw(r"\\?\UNC\another-server\share\one")).unwrap());
    }

    #[test]
    fn unknown_alias_is_still_a_network_observation_not_a_capability_refusal() {
        let original = dos_namespace(&WindowsSourceProvider::Unverified, &raw(r"\\?\UNC\server\share\one")).unwrap();
        let alias = dos_namespace(&WindowsSourceProvider::Unverified, &raw(r"\\?\UNC\alias\share\one")).unwrap();
        assert!(matches!(alias, WindowsCapacityNamespace::NetworkShare { .. }));
        assert_ne!(original, alias);
        assert!(dos_namespace(&WindowsSourceProvider::Unverified, &raw(r"\Device\HarddiskVolume1\one")).is_err());
        assert!(dos_namespace(&WindowsSourceProvider::Unverified, &raw(r"\\?\Z:\one")).is_err(),
            "an unqualified mapped-letter spelling is not a local-volume fact");
    }

    #[test]
    fn held_guid_is_volume_scoped_and_unc_query_is_bounded_and_terminated() {
        let first = guid_namespace(&raw(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\one\private")).unwrap();
        let second = guid_namespace(&raw(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\two\private")).unwrap();
        assert_eq!(first, second);
        assert!(guid_namespace(&raw(r"\\?\UNC\server\share\one")).is_err());
        assert_eq!(directory_query_path(&raw(r"\\?\UNC\server\share\one")).unwrap(), raw("\\\\?\\UNC\\server\\share\\one\\\0"));
        assert_eq!(directory_query_path(&[u16::from(b'a'); PATH_UNITS]), Err(NativeError::LimitExceeded));
        assert_eq!(directory_query_path(&[0]), Err(NativeError::Unavailable));
    }

    #[test]
    fn finite_capacity_namespaces_refuse_directory_suffixes_and_noncanonical_keys() {
        for value in [r"\\server\share\private", r"\\SERVER\Share", r"\Device\volume", "", "a\0"] {
            assert!(!WindowsCapacityNamespace::NetworkShare { source_utf16: raw(value) }.validate());
        }
        assert!(WindowsCapacityNamespace::NetworkShare { source_utf16: raw(r"\\server\share") }.validate());
        assert!(WindowsCapacityNamespace::LocalVolume { namespace_utf16: raw("i:") }.validate());
        for value in ["I:", r"i:\private", "Volume{not-a-guid}"] {
            assert!(!WindowsCapacityNamespace::LocalVolume { namespace_utf16: raw(value) }.validate());
        }
        assert!(guid_namespace(&raw(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\private"))
            .unwrap().validate());
    }

    #[test]
    #[ignore = "owned native filesystem fixture"]
    fn owned_native_query_binds_the_held_parent_and_groups_only_the_real_local_volume() {
        let (path, root) = super::super::tests::fixture();
        let first = root.create_directory("capacity-first").unwrap();
        let second = root.create_directory("capacity-second").unwrap();
        let a = first.available_to_caller_space().unwrap();
        let b = second.available_to_caller_space().unwrap();
        assert_eq!(a.directory.identity, first.snapshot().unwrap().identity);
        assert_eq!(a.directory.creation_time, first.snapshot().unwrap().creation_time);
        assert_eq!(b.directory.identity, second.snapshot().unwrap().identity);
        assert_eq!(a.volume_serial, b.volume_serial);
        assert_eq!(a.namespace, b.namespace);
        assert!(matches!(a.namespace, WindowsCapacityNamespace::LocalVolume { .. }));
        assert!(a.namespace.validate());
        eprintln!("capacity native query: root={} available_to_caller={}", path.display(), a.available_to_caller);
    }
}
