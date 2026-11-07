use super::*;
use crate::private_control::StoredSelectedParent;
use selected_destination::{HeldSelectedDestination, SelectedDestination};
use std::path::Path;

/// A paired proof captured from one held native target, never a renderer path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SelectedOverwriteTarget {
    pub name_utf16: Vec<u16>,
    pub snapshot: StoredSnapshot,
    pub sha256: String,
}
impl SelectedOverwriteTarget {
    pub(super) fn validate(&self, parent: &StoredSelectedParent) -> Result<(), FileError> {
        let name = String::from_utf16(&self.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
        validate_new_name(&name).map_err(|_| FileError::StorageIntegrity)?;
        validate_transfer_sha256(&self.sha256).map_err(|_| FileError::StorageIntegrity)?;
        if self.snapshot.directory || self.snapshot.creation_time <= 0
            || self.snapshot.length > i64::MAX as u64
            || self.snapshot.identity.volume() != parent.entity.identity.volume()
            || self.snapshot.identity.scheme() != parent.entity.identity.scheme()
            || self.snapshot.identity == parent.entity.identity {
            return Err(FileError::StorageIntegrity);
        }
        Ok(())
    }
}

pub(super) fn selected_existing_path(path: &Path) -> Result<(PathBuf, String), FileError> {
    let route = selected_source::SelectedRoute::from_directory_path(path)?;
    if route.components.is_empty() { return Err(FileError::InvalidRequest); }
    let name = path.file_name().and_then(OsStr::to_str).ok_or(FileError::InvalidRequest)?;
    validate_new_name(name)?;
    let parent = path.parent().ok_or(FileError::InvalidRequest)?;
    selected_source::SelectedRoute::from_directory_path(parent)?;
    Ok((parent.to_owned(), name.into()))
}

pub(super) fn overwrite_proof(destination: &SinkDestination)
    -> Result<(StoredSnapshot, &str), FileError> {
    match destination {
        SinkDestination::BoundRoot(bound) => {
            let target = bound.target.as_ref().ok_or(FileError::Conflict)?;
            let sha256 = bound.expected_target_sha256.as_deref().ok_or(FileError::Conflict)?;
            validate_transfer_sha256(sha256).map_err(|_| FileError::StorageIntegrity)?;
            Ok((target.snapshot, sha256))
        }
        SinkDestination::NativeOwnerSelectedDestination(selected) => {
            selected.validate()?;
            let target = selected.target.as_ref().ok_or(FileError::Conflict)?;
            Ok((target.snapshot, &target.sha256))
        }
    }
}

pub(super) fn validate_download_destination(destination: &SinkDestination, name: &str)
    -> Result<(), FileError> {
    let wide: Vec<u16> = name.encode_utf16().collect();
    match destination {
        SinkDestination::BoundRoot(bound) => match (&bound.target, &bound.expected_target_sha256) {
            (None, None) => Ok(()),
            (Some(target), Some(sha256)) => {
                validate_transfer_sha256(sha256).map_err(|_| FileError::StorageIntegrity)?;
                if target.snapshot.directory || target.snapshot.creation_time <= 0
                    || target.root_id != bound.root.root_id || target.generation != bound.root.security_generation
                    || bound.parent.root_id != target.root_id || bound.parent.generation != target.generation
                    || !bound.parent.snapshot.directory || target.path.len() != bound.parent.path.len() + 1
                    || target.path[..bound.parent.path.len()].iter().map(|part| part.identity)
                        .ne(bound.parent.path.iter().map(|part| part.identity))
                    || target.path.last().is_none_or(|part| part.name != wide
                        || part.identity != target.snapshot.identity
                        || part.creation_time.is_some_and(|birth| birth != target.snapshot.creation_time)) {
                    return Err(FileError::StorageIntegrity);
                }
                Ok(())
            }
            _ => Err(FileError::StorageIntegrity),
        },
        SinkDestination::NativeOwnerSelectedDestination(selected) => {
            selected.validate()?;
            if selected.target.as_ref().is_some_and(|target| target.name_utf16 != wide) {
                return Err(FileError::StorageIntegrity);
            }
            Ok(())
        }
    }
}

impl LocalFileManager {
    pub(super) fn check_selected_overwrite_reopen_state(&self, owner: &TrustedFileActor,
        operation: &str) -> Result<(), FileError> {
        if let Some(intent) = self.store.load(&owner.task_owner(), operation)? {
            return match intent.state {
                LocalFileEffectState::Prepared if intent.receipt.is_none() => Ok(()),
                LocalFileEffectState::Applied | LocalFileEffectState::Rejected | LocalFileEffectState::Restored => Err(FileError::Conflict),
                _ => Err(FileError::EffectUncertain),
            };
        }
        Ok(())
    }

    pub(super) fn capture_selected_overwrite_target(&self, owner: &TrustedFileActor,
        parent: &NativeDirectory, proof: &StoredSelectedParent, name: &str, limits: FileTransferLimits)
        -> Result<SelectedOverwriteTarget, FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        let exclusions = self.private_exclusions()?;
        Self::assert_public_name(&exclusions, parent.snapshot()?.into(), &name.encode_utf16().collect::<Vec<_>>())?;
        let mut file = parent.open_file(OsStr::new(name), false)?;
        let snapshot: StoredSnapshot = file.snapshot()?.into();
        Self::assert_public_entity(&exclusions, &snapshot)?;
        if snapshot.length > limits.max_object_bytes { return Err(FileError::LimitExceeded); }
        let target = SelectedOverwriteTarget { name_utf16: name.encode_utf16().collect(), snapshot,
            sha256: hash_file(&mut file, snapshot.length)? };
        target.validate(proof)?;
        if StoredSnapshot::from(file.snapshot()?) != snapshot { return Err(FileError::Conflict); }
        self.recheck_selected_source_owner(owner, &qualification)?;
        Ok(target)
    }

    /// Only before exclusive acquisition. NativeOverwrite owns subsequent CAS
    /// and content checks, so phases never reopen its exclusively held target.
    pub(super) fn check_selected_overwrite_target(&self, owner: &TrustedFileActor,
        destination: &SelectedDestination, held: &HeldSelectedDestination) -> Result<(), FileError> {
        let target = destination.target.as_ref().ok_or(FileError::Conflict)?;
        let name = String::from_utf16(&target.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
        self.check_selected_destination_held(owner, destination, held, Some(&name))?;
        let file = held.parent.open_file(&OsString::from_wide(&target.name_utf16), false)?;
        let actual: StoredSnapshot = file.snapshot()?.into();
        Self::assert_public_entity(&self.private_exclusions()?, &actual)?;
        if actual != target.snapshot { return Err(FileError::Conflict); }
        self.check_selected_destination_held(owner, destination, held, Some(&name))
    }
}

#[cfg(test)]
#[path = "selected_overwrite_tests.rs"]
mod tests;
