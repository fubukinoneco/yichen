//! Ordinary, user-owned export snapshots in the installation's resource folder.
//! The host chooses the root and actor; callers supply bytes, never target paths.
use sha2::{Digest, Sha256};
use std::path::Path;
use yichen_contracts::{
    RESOURCE_DATA_DIRECTORY, SystemResourceSaveResult, SystemSaveFileRequest, SystemSaveFileResult,
    SystemSaveFileStatus,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceSaveError {
    Invalid,
    Unavailable,
    Conflict,
    EffectUncertain,
}

pub struct ResourceDataRoot {
    #[cfg(windows)]
    directory: yichen_file_native::NativeDirectory,
    serial: std::sync::Mutex<()>,
}

impl ResourceDataRoot {
    /// Only the verified installation root is accepted by the native host.
    /// This is deliberately not derived from CWD, Data, or an active release.
    pub fn initialize(installation_root: &Path) -> Result<Self, ResourceSaveError> {
        #[cfg(windows)]
        {
            let installation = yichen_file_native::NativeDirectory::open_trusted(installation_root)
                .map_err(native_error)?;
            Ok(Self {
                directory: directory(&installation, RESOURCE_DATA_DIRECTORY)?,
                serial: std::sync::Mutex::new(()),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = installation_root;
            Err(ResourceSaveError::Unavailable)
        }
    }

    /// Each distinct complete file is an immutable content-addressed snapshot.
    /// Saving identical bytes again is idempotent; edited external files are
    /// never overwritten. Reading-session drafts remain their existing owner's job.
    pub fn save(
        &self,
        person_id: &str,
        producer_id: &str,
        request: &SystemSaveFileRequest,
    ) -> Result<SystemResourceSaveResult, ResourceSaveError> {
        request.validate().map_err(|_| ResourceSaveError::Invalid)?;
        for scope in [person_id, producer_id] {
            if scope.len() > 128
                || scope.is_empty()
                || !scope
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(ResourceSaveError::Invalid);
            }
            yichen_file_native::validate_new_name(scope).map_err(|_| ResourceSaveError::Invalid)?;
        }
        let name = if request.suggested_name.rsplit_once('.').is_some() {
            request.suggested_name.clone()
        } else {
            format!("{}.{}", request.suggested_name, request.format)
        };
        yichen_file_native::validate_new_name(&name).map_err(|_| ResourceSaveError::Invalid)?;
        let digest = format!("{:x}", Sha256::digest(&request.bytes));
        let _guard = self
            .serial
            .lock()
            .map_err(|_| ResourceSaveError::Unavailable)?;
        #[cfg(windows)]
        {
            let actor = directory(&self.directory, person_id)?;
            let producer = directory(&actor, producer_id)?;
            let destination = directory(&producer, &digest)?;
            use yichen_file_native::NativeError;
            match destination.open_file(std::ffi::OsStr::new(&name), false) {
                Ok(mut file) => verify_bytes(&mut file, &request.bytes)?,
                Err(NativeError::NotFound) => {
                    let mut nonce = [0u8; 12];
                    getrandom::fill(&mut nonce).map_err(|_| ResourceSaveError::Unavailable)?;
                    let nonce = nonce
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>();
                    let mut stage = destination
                        .create_file(&format!(".pending-{nonce}.tmp"))
                        .map_err(native_error)?;
                    // Once writing starts, retain an uncertain stage for recovery.
                    // No path-based deletion, overwrite, or automatic replay.
                    for (index, chunk) in request.bytes.chunks(1_048_576).enumerate() {
                        stage
                            .write_range((index * 1_048_576) as u64, chunk)
                            .map_err(|_| ResourceSaveError::EffectUncertain)?;
                    }
                    stage
                        .sync()
                        .map_err(|_| ResourceSaveError::EffectUncertain)?;
                    verify_bytes(&mut stage, &request.bytes)
                        .map_err(|_| ResourceSaveError::EffectUncertain)?;
                    stage
                        .rename_to(&destination, &name)
                        .map_err(|error| match error {
                            NativeError::Conflict => ResourceSaveError::Conflict,
                            _ => ResourceSaveError::EffectUncertain,
                        })?;
                }
                Err(error) => return Err(native_error(error)),
            }
            Ok(SystemResourceSaveResult {
                file: SystemSaveFileResult {
                    status: SystemSaveFileStatus::Saved,
                    display_name: Some(name.clone()),
                    size_bytes: Some(request.bytes.len() as u32),
                    failure: None,
                    message_key: "system_file_picker.resource_file.saved".into(),
                },
                relative_path: format!(
                    "{RESOURCE_DATA_DIRECTORY}/{person_id}/{producer_id}/{digest}/{name}"
                ),
                sha256: digest,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (name, digest);
            Err(ResourceSaveError::Unavailable)
        }
    }
}

#[cfg(windows)]
fn native_error(error: yichen_file_native::NativeError) -> ResourceSaveError {
    #[cfg(test)]
    eprintln!("resource_save native boundary: {error:?}");
    use yichen_file_native::NativeError;
    match error {
        NativeError::Conflict | NativeError::VersionConflict => ResourceSaveError::Conflict,
        NativeError::InvalidName | NativeError::UnsafeObject => ResourceSaveError::Invalid,
        NativeError::EffectUncertain => ResourceSaveError::EffectUncertain,
        _ => ResourceSaveError::Unavailable,
    }
}

#[cfg(windows)]
fn directory(
    parent: &yichen_file_native::NativeDirectory,
    name: &str,
) -> Result<yichen_file_native::NativeDirectory, ResourceSaveError> {
    use yichen_file_native::NativeError;
    match parent.open_directory(std::ffi::OsStr::new(name)) {
        Ok(value) => Ok(value),
        Err(NativeError::NotFound) => match parent.create_directory(name) {
            Ok(value) => Ok(value),
            Err(NativeError::Conflict) => parent
                .open_directory(std::ffi::OsStr::new(name))
                .map_err(native_error),
            Err(error) => Err(native_error(error)),
        },
        Err(error) => Err(native_error(error)),
    }
}

#[cfg(windows)]
fn verify_bytes(
    file: &mut yichen_file_native::NativeFile,
    expected: &[u8],
) -> Result<(), ResourceSaveError> {
    let snapshot = file.snapshot().map_err(native_error)?;
    if snapshot.length != expected.len() as u64 {
        return Err(ResourceSaveError::Conflict);
    }
    for (index, chunk) in expected.chunks(1_048_576).enumerate() {
        if file
            .read_range(snapshot, (index * 1_048_576) as u64, chunk.len() as u32)
            .map_err(native_error)?
            != chunk
        {
            return Err(ResourceSaveError::Conflict);
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests;
