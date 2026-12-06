use super::*;

fn confirmed_browse_location_error(error: yichen_file_native::NativeError) -> FileError {
    match error {
        // Only a retained cap's whole-route snapshot uses this mapping. A
        // normal List version race must remain Conflict, not trigger Home.
        yichen_file_native::NativeError::NotFound
        | yichen_file_native::NativeError::VersionConflict => FileError::BrowseLocationChanged,
        other => other.into(),
    }
}

fn same_location_entity(expected: StoredSnapshot, actual: StoredSnapshot) -> bool {
    expected.directory && actual.directory && expected.identity == actual.identity
        && expected.creation_time == actual.creation_time
}

impl NativeBackend {
    fn open_browse_connected(
        &self,
        root: &ConnectedRoot,
        scheme: Option<yichen_file_native::WindowsIdentityScheme>,
        view: Option<&LocalFileReadView>,
    ) -> Result<NativeDirectory, yichen_file_native::NativeError> {
        match self {
            NativeBackend::InProcess if view.is_none() => Ok(NativeDirectory::InProcess(
                yichen_file_native::NativeDirectory::open_browse_connected_with_scheme(root, scheme)?)),
            NativeBackend::Worker(worker) if view.is_some() => Ok(NativeDirectory::Worker(
                worker.open_connected(root, scheme, view)?)),
            _ => Err(yichen_file_native::NativeError::Unavailable),
        }
    }
}

impl NativeDirectory {
    pub(in crate::domain) fn is_browse_read_only(&self) -> bool {
        match self {
            NativeDirectory::InProcess(directory) => directory.is_browse_read_only(),
            NativeDirectory::Worker(directory) => directory.is_browse_read_only(),
        }
    }
}

impl LocalFileManager {
    pub(in crate::domain) fn open_owner_browse_root(&self, root: &RootBinding, read: Option<&LocalFileReadView>)
        -> Result<NativeDirectory, FileError> {
        self.qualify_root_source_for_view(root, read)?;
        let directory = self.native.open_browse_connected(&ConnectedRoot {
            path: PathBuf::from(OsString::from_wide(&root.host_path_utf16)),
            source: OsString::from_wide(&root.trusted_source_utf16),
            label: root.label.clone(), network: root.network,
        }, Some(root.identity.scheme()), read);
        let directory = match directory {
            Ok(directory) => directory,
            Err(yichen_file_native::NativeError::UnsupportedIdentityProfile) if root.continuity.is_some() =>
                return self.quarantine_root(root, RootIdentityContradiction::ProfileChanged),
            Err(yichen_file_native::NativeError::UnsafeObject) =>
                return self.quarantine_root(root, RootIdentityContradiction::UnsafeCurrentObject),
            Err(yichen_file_native::NativeError::VersionConflict) => return Err(FileError::Unavailable),
            Err(error) => return Err(error.into()),
        };
        self.qualify_open_root(root, &directory)?;
        Ok(directory)
    }

    /// The current read cap proves its complete original native opening chain
    /// once. Stored entered observations are not new A1 location observations.
    pub(super) fn validate_owner_browse_lineage_location(
        &self,
        actor: &TrustedFileActor,
        scope: &BrowseScope,
        expected_bookmark: Option<&BoundEntry>,
        entry: &BoundEntry,
        directory: &OwnerBrowseLineage,
        read: Option<&LocalFileReadView>,
        now: u64,
    ) -> Result<StoredSnapshot, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        self.registry.lock().map_err(|_| FileError::Unavailable)?
            .check_browse_bookmark(&actor.binding(), scope, expected_bookmark, now)?;
        let root = self.root(&entry.root_id)?;
        directory.check_entry(&root, entry)?;
        self.qualify_root_source_for_view(&root, read)?;
        if directory.visited().any(|(_, cap, _)| !cap.is_browse_read_only()) {
            return Err(FileError::Denied);
        }
        let actual: StoredSnapshot = directory.current_cap()?.snapshot()
            .map_err(confirmed_browse_location_error)?.into();
        directory.check_current(&root, entry, actual)?;
        // Root provider/profile/quarantine checks remain independent of route
        // proof. They are not repeated separately for each entered child.
        let root_actual = self.qualify_open_root(&root, directory.root_cap()?)?;
        let exclusions = self.private_exclusions()?;
        let mut previous = None;
        for (index, (component, _, expected)) in directory.visited().enumerate() {
            // Seed/click bind these exact observations to the same read chain;
            // the current cap's one route proof includes every such ancestor.
            let observed = if index == 0 { root_actual } else { expected };
            if !same_location_entity(expected, observed) { return Err(FileError::StaleReference); }
            if let Some(component) = component {
                if root.private_control.as_ref().is_some_and(|private|
                    private.identity == component.identity || private.name_utf16 == component.name) {
                    return Err(FileError::Denied);
                }
                Self::assert_owner_browse_public_name(&exclusions,
                    previous.ok_or(FileError::StorageIntegrity)?, &component.name)?;
            }
            Self::assert_public_entity(&exclusions, &observed)?;
            previous = Some(observed);
        }
        Self::assert_public_entity(&exclusions, &actual)?;
        directory.check_current(&self.root(&entry.root_id)?, entry, actual)?;
        self.registry.lock().map_err(|_| FileError::Unavailable)?
            .check_browse_bookmark(&actor.binding(), scope, expected_bookmark, now)?;
        self.check_actor(actor)?;
        Ok(actual)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_file_native::NativeError;

    #[test]
    fn only_confirmed_retained_route_changes_receive_the_location_changed_code() {
        assert_eq!(confirmed_browse_location_error(NativeError::NotFound), FileError::BrowseLocationChanged);
        assert_eq!(confirmed_browse_location_error(NativeError::VersionConflict), FileError::BrowseLocationChanged);
        for (error, expected) in [
            (NativeError::Conflict, FileError::Conflict),
            (NativeError::AccessDenied, FileError::Denied),
            (NativeError::Unavailable, FileError::Unavailable),
            (NativeError::LimitExceeded, FileError::LimitExceeded),
        ] {
            assert_eq!(confirmed_browse_location_error(error), expected);
        }
        assert_eq!(FileError::from(NativeError::VersionConflict), FileError::Conflict,
            "ordinary directory contents/version races do not acquire browse recovery semantics");
    }

    #[test]
    fn location_entity_check_keeps_unknown_raw_birth_exact_and_not_a_permission_proof() {
        let expected = StoredSnapshot {
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
            directory: true, length: 0, creation_time: 0, last_write_time: 1, change_time: 1, attributes: 0x10,
        };
        assert!(same_location_entity(expected, expected));
        let mut actual = expected;
        actual.creation_time = -1;
        assert!(!same_location_entity(expected, actual));
        actual.creation_time = 1;
        assert!(!same_location_entity(expected, actual));
        actual = expected;
        actual.identity = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] };
        assert!(!same_location_entity(expected, actual));
    }
}
