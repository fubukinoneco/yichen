use std::{ffi::OsStr, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Instant};

use yichen_transfer::core::TransferSource;

use super::{choices::{ChoiceError, ChoiceScope, Choices, Purpose}, picker_contract::{FileChoice, FilePickPurpose}, recovery::Entity,
    source::HeldSource, recovery::DestinationPurpose,
    platform::{NativeError, NativeFiles, RemoteDirectory, entity, validate_new_name}};

impl From<FilePickPurpose> for Purpose {
    fn from(value: FilePickPurpose) -> Self {
        match value { FilePickPurpose::UploadSource => Self::UploadSource,
            FilePickPurpose::DownloadDestination => Self::DownloadDestination }
    }
}

pub(super) struct HeldDestination {
    pub parent: RemoteDirectory,
    pub parent_entity: Entity,
    pub parent_path: PathBuf,
    pub file_name: String,
    pub purpose: DestinationPurpose,
}

impl HeldDestination {
    fn open(native: &NativeFiles, selected: &Path) -> Result<Self, NativeError> {
        let parent_path = selected.parent().ok_or(NativeError::InvalidName)?;
        let name = selected.file_name().and_then(OsStr::to_str).ok_or(NativeError::InvalidName)?;
        validate_new_name(name)?;
        let parent = native.open_selected_directory(parent_path)?;
        let parent_entity = entity(parent.snapshot()?)?;
        // This first receiver only creates a new final file. The dialog's
        // overwrite confirmation cannot authorize a different native effect.
        match parent.open_file(OsStr::new(name), false) {
            Err(NativeError::NotFound) => {},
            Ok(_) => return Err(NativeError::Conflict),
            Err(error) => return Err(error),
        }
        Ok(Self { parent, parent_entity, parent_path: parent_path.to_owned(), file_name: name.into(),
            purpose: DestinationPurpose::UserSelected })
    }

    pub(super) fn private_cache(native: &NativeFiles, storage_owner: &str, cache_object_id: &str)
        -> Result<Self, NativeError> {
        if cache_object_id.len() != 64 || !cache_object_id.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err(NativeError::InvalidName);
        }
        let (parent, _private, parent_path) = native.cache_parent(storage_owner, true)?;
        let parent_entity = entity(parent.snapshot()?)?;
        Ok(Self { parent, parent_entity, parent_path, file_name: format!("{cache_object_id}.body"),
            purpose: DestinationPurpose::PrivateAppearanceCache { cache_object_id: cache_object_id.into() } })
    }

    pub(super) fn private_userdata(native: &NativeFiles, storage_owner: &str, result_id: &str,
        component_id: &str, relative_path: &str, operation: yichen_contracts::ComponentUserDataDownloadOperation)
        -> Result<Self, NativeError> {
        if result_id.len() != 64 || !result_id.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err(NativeError::InvalidName);
        }
        yichen_contracts::validate_component_user_data_transfer_path(relative_path,
            operation == yichen_contracts::ComponentUserDataDownloadOperation::List).map_err(|_| NativeError::InvalidName)?;
        let (parent, _private, parent_path) = native.userdata_parent(storage_owner, true)?;
        let parent_entity = entity(parent.snapshot()?)?;
        Ok(Self { parent, parent_entity, parent_path, file_name: format!("{result_id}.body"),
            purpose: DestinationPurpose::PrivateUserDataResult { result_id: result_id.into(), component_id: component_id.into(),
                relative_path: relative_path.into(), operation } })
    }

    pub(super) fn verify(&self) -> Result<(), NativeError> {
        if entity(self.parent.snapshot()?)? != self.parent_entity { return Err(NativeError::VersionConflict); }
        Ok(())
    }
}

pub(super) enum HeldChoice {
    Source { source: HeldSource, native_locator: PathBuf },
    Destination(HeldDestination),
}

#[derive(Default)]
pub(crate) struct FilePicker {
    choices: Mutex<Choices<HeldChoice>>,
    selecting: Arc<AtomicBool>,
    pub(super) workspace_uploads: super::workspace_port::WorkspaceUploads,
}

/// Acquired before dispatching a blocking system dialog, not inside it.
/// A timeout or hidden view does not fabricate dialog completion or free it.
pub(crate) struct PickAdmission(Arc<AtomicBool>);
impl Drop for PickAdmission {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

impl FilePicker {
    #[cfg(feature = "owned-consumer-fixture")]
    pub(crate) fn arm_workspace_upload_after_verified(&self, operation: &str, count: usize)
        -> Result<(), yichen_interconnect::client::ClientError> {
        self.workspace_uploads.arm_after_verified(operation, count)
    }

    pub(crate) fn begin(&self) -> Result<PickAdmission, &'static str> {
        self.selecting.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "remote.control_busy")?;
        Ok(PickAdmission(self.selecting.clone()))
    }

    /// Called only with the Rust dialog's return value, never an IPC path.
    /// Recheck revalidates the native authenticated source after held IO.
    pub(super) fn publish(&self, admission: &PickAdmission, native: &NativeFiles, scope: ChoiceScope, purpose: FilePickPurpose,
        selected: PathBuf, recheck: impl FnOnce() -> Result<(), &'static str>) -> Result<FileChoice, &'static str> {
        if !Arc::ptr_eq(&self.selecting, &admission.0) { return Err("client.selection_invalid"); }
        let display_name = selected.file_name().and_then(OsStr::to_str)
            .filter(|name| !name.is_empty() && name.encode_utf16().count() <= 255)
            .ok_or("client.selection_invalid")?.to_owned();
        let (value, size_bytes) = match purpose {
            FilePickPurpose::UploadSource => {
                let object_id = yichen_interconnect::client::random_hex::<32>()?;
                let source = HeldSource::open(native, &selected, &object_id).map_err(native_error)?;
                let size = source.describe().map_err(|_| "transfer.source_unavailable")?.total_bytes;
                yichen_transfer::select_new_transfer_chunk_bytes(size, Default::default())
                    .map_err(|_| "transfer.limited")?;
                (HeldChoice::Source { source, native_locator: selected }, Some(size))
            }
            FilePickPurpose::DownloadDestination =>
                (HeldChoice::Destination(HeldDestination::open(native, &selected).map_err(native_error)?), None),
        };
        recheck()?;
        let reference = self.choices.lock().map_err(|_| "client.state_unavailable")?
            .insert(scope, purpose.into(), value, Instant::now()).map_err(choice_error)?;
        Ok(FileChoice { reference, purpose, display_name, size_bytes })
    }

    pub(super) fn take(&self, reference: &str, scope: &ChoiceScope, purpose: FilePickPurpose)
        -> Result<HeldChoice, &'static str> {
        self.choices.lock().map_err(|_| "client.state_unavailable")?
            .take(reference, scope, purpose.into(), Instant::now()).map_err(choice_error)
    }

    pub(super) fn take_for_workspace(&self, reference: &str, scope: &crate::state::Scope, purpose: FilePickPurpose)
        -> Result<(ChoiceScope, HeldChoice), &'static str> {
        self.choices.try_lock().map_err(|_| "remote.control_busy")?.take_checked(reference, purpose.into(), Instant::now(), |chosen| {
            chosen.identity_epoch == scope.epoch && chosen.source_id == scope.workspace_id
                && chosen.source_revision == scope.source_revision
                && chosen.storage_owner == scope.material.identity.identity().person_id().as_str()
                && matches!(&chosen.actor, yichen_contracts::TransferActor::ServerMember { device_id, .. }
                    if device_id == scope.material.device.license().device_id().as_str())
        }).map_err(choice_error)
    }

    pub(super) fn capture_workspace_upload<R>(&self, reference: &str, scope: &crate::state::Scope,
        reserve: impl FnOnce(&ChoiceScope) -> Result<R, yichen_interconnect::client::ClientError>)
        -> Result<(ChoiceScope, HeldChoice, R), yichen_interconnect::client::ClientError> {
        let mut choices = self.choices.try_lock().map_err(|_| "remote.control_busy")?;
        // Reserve the bounded same-op owner before consuming the ref. The
        // same picker lock spans reserve/take, never a worker or network call.
        choices.take_reserved(reference, Purpose::UploadSource, Instant::now(), |chosen| {
            if chosen.identity_epoch != scope.epoch || chosen.source_id != scope.workspace_id
                || chosen.source_revision != scope.source_revision
                || chosen.storage_owner != scope.material.identity.identity().person_id().as_str()
                || !matches!(&chosen.actor, yichen_contracts::TransferActor::ServerMember { device_id, .. }
                    if device_id == scope.material.device.license().device_id().as_str()) {
                return Err("remote.request_context_changed".into());
            }
            reserve(chosen)
        })
    }

    pub(super) fn release(&self, reference: &str, scope: &ChoiceScope) -> Result<(), &'static str> {
        self.choices.lock().map_err(|_| "client.state_unavailable")?
            .release(reference, scope).map_err(choice_error)
    }

    pub(crate) fn prune(&self) {
        if let Ok(mut choices) = self.choices.lock() { choices.prune(Instant::now()); }
    }

    pub(crate) fn clear_unused(&self) {
        if let Ok(mut choices) = self.choices.lock() { choices.clear(); }
    }

    pub(crate) fn revoke_source(&self, source_id: &str) {
        if let Ok(mut choices) = self.choices.lock() { choices.revoke_source(source_id); }
    }
}

fn choice_error(error: ChoiceError) -> &'static str {
    error.code()
}

fn native_error(error: NativeError) -> &'static str {
    match error {
        NativeError::Conflict | NativeError::VersionConflict => "transfer.conflict",
        NativeError::InvalidName | NativeError::UnsafeObject => "client.selection_invalid",
        NativeError::LimitExceeded => "transfer.limited",
        _ => "client.selection_unavailable",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_native_dialog_is_admitted_until_the_actual_call_returns() {
        let picker = FilePicker::default();
        let dialog = picker.begin().unwrap();
        assert!(matches!(picker.begin(), Err("remote.control_busy")));
        picker.clear_unused();
        assert!(matches!(picker.begin(), Err("remote.control_busy")));
        drop(dialog);
        assert!(picker.begin().is_ok());
    }

}
