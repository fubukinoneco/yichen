use super::*;

pub(super) const BROWSE_CHAIN_LIMIT: usize = 512;

#[derive(Clone)]
enum BrowseRoute {
    Anchor {
        name: Vec<u16>,
        mapping: Option<ConnectedDriveMapping>,
    },
    Child(Vec<u16>),
}

pub(super) struct BrowseLocation {
    route: BrowseRoute,
    observed: ObjectSnapshot,
}

/// A command-local read borrow. Its strict handles are never exposed as caps.
pub(super) struct NativeBrowseReadScope<'a> {
    original: &'a NativeDirectory,
    entered: Vec<(NativeDirectory, NativeDirectory, ObjectSnapshot)>,
    mapping: Option<ConnectedDriveMapping>,
}

fn same_browse_entity(expected: ObjectSnapshot, actual: ObjectSnapshot) -> bool {
    expected.directory
        && actual.directory
        && expected.identity == actual.identity
        && expected.creation_time == actual.creation_time
}

fn browse_route_error(error: NativeError) -> NativeError {
    match error {
        NativeError::NotFound => NativeError::VersionConflict,
        other => other,
    }
}

fn open_browse_directory(
    parent: Option<HANDLE>,
    name: &[u16],
) -> Result<File, NativeError> {
    nt_open_with_access(
        parent,
        name,
        FILE_OPEN,
        true,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE | READ_CONTROL | FILE_LIST_DIRECTORY | FILE_TRAVERSE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        null_mut(),
    )
}

impl NativeDirectory {
    pub fn is_browse_read_only(&self) -> bool {
        self.0.browse_location.is_some()
    }

    pub(super) fn require_strict(&self) -> Result<(), NativeError> {
        if self.is_browse_read_only() {
            Err(NativeError::AccessDenied)
        } else {
            Ok(())
        }
    }

    fn from_browse_file(
        file: File,
        parent: Option<Self>,
        route: BrowseRoute,
        scheme: WindowsIdentityScheme,
        provider: WindowsSourceProvider,
    ) -> Result<Self, NativeError> {
        let observed = snapshot_with_provider(&file, scheme, &provider)?;
        Self::from_browse_observation(observed, parent, route, scheme, provider)
    }

    fn from_browse_observation(
        observed: ObjectSnapshot,
        parent: Option<Self>,
        route: BrowseRoute,
        scheme: WindowsIdentityScheme,
        provider: WindowsSourceProvider,
    ) -> Result<Self, NativeError> {
        match (&parent, &route) {
            (None, BrowseRoute::Anchor { .. }) => {}
            (Some(parent), BrowseRoute::Child(_)) if parent.is_browse_read_only() => {}
            _ => return Err(NativeError::AccessDenied),
        }
        if !observed.directory {
            return Err(NativeError::UnsafeObject);
        }
        Ok(Self(Arc::new(DirectoryInner {
            file: None,
            _parent: parent,
            enumerate: Mutex::new(()),
            scheme,
            provider,
            browse_location: Some(BrowseLocation { route, observed }),
        })))
    }

    fn finish_browse_open(directory: Self, pinned: Self) -> Result<Self, NativeError> {
        let mut expected = Some(directory.clone());
        // The leaf owner retains the whole strict chain until every ancestor
        // observation is checked; walking parents must not release pins early.
        let mut actual = Some(pinned.clone());
        let mut depth = 0;
        loop {
            match (expected.take(), actual.take()) {
                (None, None) => return Ok(directory),
                (Some(logical), Some(pin)) => {
                    if depth == BROWSE_CHAIN_LIMIT { return Err(NativeError::LimitExceeded); }
                    depth += 1;
                    if logical.0.file.is_some() || logical.0.browse_location.as_ref()
                        .ok_or(NativeError::UnsafeObject)?.observed != pin.snapshot()? {
                        return Err(NativeError::VersionConflict);
                    }
                    expected = logical.0._parent.clone();
                    actual = pin.0._parent.clone();
                }
                _ => return Err(NativeError::UnsafeObject),
            }
        }
    }

    /// Only the already-qualified Windows connection supplies this host route.
    pub fn open_browse_connected_with_scheme(
        source: &ConnectedRoot,
        expected: Option<WindowsIdentityScheme>,
    ) -> Result<Self, NativeError> {
        if !source.network {
            if expected == Some(WindowsIdentityScheme::WindowsFileIndex64) {
                return Err(NativeError::UnsupportedIdentityProfile);
            }
            return Self::open_browse_trusted(&source.path);
        }
        let mut components = source.path.components();
        let letter = match components.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter.to_ascii_uppercase(),
                _ if expected != Some(WindowsIdentityScheme::WindowsFileIndex64) => {
                    return Self::open_browse_trusted(&source.path);
                }
                _ => return Err(NativeError::UnsupportedIdentityProfile),
            },
            _ => return Err(NativeError::InvalidName),
        };
        let mapping = ConnectedDriveMapping::query(letter)?;
        if mapping.remote != source.source {
            return Err(NativeError::VersionConflict);
        }
        let prefix: Vec<_> = r"\Device\Mup\;LanmanRedirector\".encode_utf16().collect();
        let provider = if mapping.native_route.starts_with(&prefix) {
            WindowsSourceProvider::WindowsLanmanRedirector {
                remote_source: mapping.remote.clone(),
            }
        } else {
            WindowsSourceProvider::Unverified
        };
        let mut name = mapping.native_route.clone();
        name.push(b'\\' as u16);
        let file = nt_open_fixed_handle(None, &name, FILE_OPEN, true, false, false, null_mut())?;
        let evidence = identity_evidence::handle_evidence(&file)?;
        let scheme = choose_connected_scheme(&evidence, &provider, expected)?;
        let mut pinned = Self::from_file_bound(file, None, scheme, provider.clone())?;
        let mut directory = Self::from_browse_observation(
            pinned.snapshot()?,
            None,
            BrowseRoute::Anchor {
                name,
                mapping: Some(mapping.clone()),
            },
            scheme,
            provider,
        )?;
        mapping.unchanged()?;
        for component in components {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    let raw = existing_name(name)?;
                    pinned = pinned.open_directory(name)?;
                    directory = Self::from_browse_observation(pinned.snapshot()?, Some(directory),
                        BrowseRoute::Child(raw), scheme, pinned.0.provider.clone())?;
                }
                _ => return Err(NativeError::InvalidName),
            }
        }
        mapping.unchanged()?;
        Self::finish_browse_open(directory, pinned)
    }

    fn open_browse_trusted(path: &Path) -> Result<Self, NativeError> {
        if !path.is_absolute() {
            return Err(NativeError::InvalidName);
        }
        let mut components = path.components();
        let prefix = match components.next() {
            Some(Component::Prefix(prefix)) => prefix.kind(),
            _ => return Err(NativeError::InvalidName),
        };
        let name = match prefix {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => format!("\\??\\{}:\\", letter as char)
                .encode_utf16()
                .collect::<Vec<_>>(),
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                let mut name: Vec<_> = "\\??\\UNC\\".encode_utf16().collect();
                name.extend(server.encode_wide());
                name.push(b'\\' as u16);
                name.extend(share.encode_wide());
                name.push(b'\\' as u16);
                name
            }
            _ => return Err(NativeError::InvalidName),
        };
        let provider = match prefix {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => WindowsSourceProvider::LocalKernelVolume,
            _ => WindowsSourceProvider::Unverified,
        };
        let file = nt_open_fixed_handle(None, &name, FILE_OPEN, true, false, false, null_mut())?;
        let mut pinned = Self::from_file_bound(file, None, WindowsIdentityScheme::WindowsFileId128, provider.clone())?;
        let mut directory = Self::from_browse_observation(
            pinned.snapshot()?,
            None,
            BrowseRoute::Anchor { name, mapping: None },
            WindowsIdentityScheme::WindowsFileId128,
            provider,
        )?;
        for component in components {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    let raw = existing_name(name)?;
                    pinned = pinned.open_directory(name)?;
                    directory = Self::from_browse_observation(pinned.snapshot()?, Some(directory),
                        BrowseRoute::Child(raw), pinned.0.scheme, pinned.0.provider.clone())?;
                }
                _ => return Err(NativeError::InvalidName),
            }
        }
        Self::finish_browse_open(directory, pinned)
    }

    /// One pin for the entire command, including all metadata-batch siblings.
    pub(super) fn with_browse_read<T>(
        &self,
        read: impl FnOnce(&NativeBrowseReadScope<'_>) -> Result<T, NativeError>,
    ) -> Result<T, NativeError> {
        let scope = NativeBrowseReadScope::acquire(self)?;
        let value = read(&scope)?;
        scope.finish()?;
        Ok(value)
    }
}

impl<'a> NativeBrowseReadScope<'a> {
    fn acquire(original: &'a NativeDirectory) -> Result<Self, NativeError> {
        let mut chain = Vec::new();
        let mut next = Some(original.clone());
        while let Some(directory) = next {
            if chain.len() == BROWSE_CHAIN_LIMIT {
                return Err(NativeError::LimitExceeded);
            }
            if !directory.is_browse_read_only() {
                return Err(NativeError::AccessDenied);
            }
            next = directory.0._parent.clone();
            chain.push(directory);
        }
        chain.reverse();
        let mut entered: Vec<(NativeDirectory, NativeDirectory, ObjectSnapshot)> = Vec::with_capacity(chain.len());
        let mut mapping = None;
        for (index, original) in chain.into_iter().enumerate() {
            let location = original.0.browse_location.as_ref().ok_or(NativeError::AccessDenied)?;
            if original.0.file.is_some() { return Err(NativeError::UnsafeObject); }
            let pinned = match &location.route {
                BrowseRoute::Anchor { name, mapping: source } if index == 0 => {
                    if let Some(source) = source {
                        source.unchanged()?;
                        mapping = Some(source.clone());
                    }
                    let file = nt_open_fixed_handle(None, name, FILE_OPEN, true, false, false, null_mut())
                        .map_err(browse_route_error)?;
                    NativeDirectory::from_file_bound(file, None, original.0.scheme, original.0.provider.clone())?
                }
                BrowseRoute::Child(name) if index > 0 => entered.last()
                    .ok_or(NativeError::UnsafeObject)?.1
                    .open_directory(&OsString::from_wide(name)).map_err(browse_route_error)?,
                _ => return Err(NativeError::UnsafeObject),
            };
            let before = pinned.snapshot()?;
            if !same_browse_entity(location.observed, before) {
                return Err(NativeError::VersionConflict);
            }
            entered.push((original, pinned, before));
        }
        Ok(Self { original, entered, mapping })
    }

    fn current(&self) -> Result<&NativeDirectory, NativeError> {
        self.entered.last().map(|(_, pinned, _)| pinned).ok_or(NativeError::UnsafeObject)
    }

    fn finish(&self) -> Result<(), NativeError> {
        for (original, pinned, before) in &self.entered {
            let expected = original.0.browse_location.as_ref().ok_or(NativeError::AccessDenied)?.observed;
            let after = pinned.snapshot()?;
            if original.0.file.is_some() { return Err(NativeError::UnsafeObject); }
            if !same_browse_entity(expected, after) {
                return Err(NativeError::VersionConflict);
            }
            if *before != after { return Err(NativeError::Conflict); }
        }
        if let Some(mapping) = &self.mapping { mapping.unchanged()?; }
        Ok(())
    }

    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        self.current()?.snapshot()
    }

    pub(super) fn open_display_handle(&self) -> Result<File, NativeError> {
        let ((original, _, _), parents) = self.entered.split_last().ok_or(NativeError::UnsafeObject)?;
        let location = original.0.browse_location.as_ref().ok_or(NativeError::AccessDenied)?;
        match (&location.route, parents.last()) {
            (BrowseRoute::Anchor { name, .. }, None) =>
                open_browse_directory(None, name).map_err(browse_route_error),
            (BrowseRoute::Child(name), Some((_, parent, _))) =>
                open_browse_directory(Some(parent.handle()?), name).map_err(browse_route_error),
            _ => Err(NativeError::UnsafeObject),
        }
    }

    pub fn continuity_evidence(&self) -> Result<WindowsRootContinuityEvidence, NativeError> {
        self.current()?.continuity_evidence()
    }

    pub fn identity_evidence(&self) -> Result<WindowsHandleIdentityEvidence, NativeError> {
        self.current()?.identity_evidence()
    }

    pub(super) fn list_records_with_parent(&self, skip: usize, limit: usize)
        -> Result<(ObjectSnapshot, Vec<DirectoryListingRecord>, bool), NativeError> {
        self.current()?.list_records_with_parent(skip, limit)
    }

    pub(super) fn visit_directory_records(&self,
        before_query: impl FnMut() -> Result<(), NativeError>,
        visit: impl FnMut(DirectoryListingRecord) -> Result<bool, NativeError>)
        -> Result<ObjectSnapshot, NativeError> {
        self.current()?.visit_strict_directory_records(before_query, visit)
    }

    pub fn metadata(&self, name: &OsStr) -> Result<ObjectSnapshot, NativeError> {
        self.current()?.metadata(name)
    }

    pub fn metadata_batch(&self, names: &[OsString]) -> Result<Vec<Result<ObjectSnapshot, NativeError>>, NativeError> {
        self.current()?.metadata_batch(names)
    }

    pub fn open_directory(&self, name: &OsStr) -> Result<NativeDirectory, NativeError> {
        let raw = existing_name(name)?;
        let file = open_browse_directory(Some(self.current()?.handle()?), &raw)?;
        // Only route observations and logical parents leave the command pin.
        NativeDirectory::from_browse_file(file, Some(self.original.clone()), BrowseRoute::Child(raw),
            self.original.0.scheme, self.original.0.provider.clone())
    }
}

#[cfg(test)]
mod tests;
