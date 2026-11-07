use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::TransferObjectRef;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use super::{recovery::{Entity, NativePathLocator}, platform::{NativeError, NativeFiles, ObjectSnapshot,
    RemoteDirectory, RemoteFile, decode_path, encode_path, entity, require_cold_entity}};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceProof {
    #[cfg_attr(windows, serde(rename = "source_path_windows_utf16"))]
    #[cfg_attr(any(target_os = "macos", target_os = "linux"), serde(rename = "source_path_unix_bytes"))]
    pub locator: NativePathLocator,
    pub parent: Entity,
    pub entity: Entity,
    pub object: TransferObjectRef,
    pub total_bytes: u64,
}

impl SourceProof {
    pub(super) fn validate(&self) -> Result<(), NativeError> {
        decode_path(&self.locator)?;
        self.object.validate().map_err(|_| NativeError::InvalidName)?;
        if self.object.domain != "system.local_file_manager" || self.object.binding_generation != 1
            || !hex64(&self.object.object_id) || !hex64(&self.object.version)
            || self.total_bytes > yichen_transfer::core::CoreLimits::default().max_object_bytes {
            return Err(NativeError::InvalidName);
        }
        Ok(())
    }
}

/// Held immutable source only. The native selection registry separately binds
/// this value to the current source/session/picker scope; it never enters IPC.
pub(super) struct HeldSource {
    file: RemoteFile,
    parent: RemoteDirectory,
    snapshot: ObjectSnapshot,
    object: TransferObjectRef,
    proof: SourceProof,
}

impl HeldSource {
    pub(super) fn open(native: &NativeFiles, selected: &Path, native_object_id: &str)
        -> Result<Self, NativeError> {
        if native_object_id.len() != 64 || !native_object_id.bytes().all(|byte|
            byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) { return Err(NativeError::InvalidName); }
        let parent = native.open_selected_directory(selected.parent().ok_or(NativeError::InvalidName)?)?;
        let parent_entity = entity(parent.snapshot()?)?;
        let file = parent.open_file(selected.file_name().ok_or(NativeError::InvalidName)?, false)?;
        let snapshot = file.snapshot()?;
        if snapshot.directory { return Err(NativeError::UnsafeObject); }
        let source_entity = entity(snapshot)?;
        let bytes = serde_json::to_vec(&(&source_entity, snapshot.length, snapshot.last_write_time,
            snapshot.change_time, snapshot.attributes)).map_err(|_| NativeError::Unavailable)?;
        let version: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
        let object = TransferObjectRef { domain: "system.local_file_manager".into(),
            object_id: native_object_id.into(), version, binding_generation: 1 };
        object.validate().map_err(|_| NativeError::InvalidName)?;
        let proof = SourceProof { locator: encode_path(selected)?, parent: parent_entity,
            entity: source_entity, object: object.clone(), total_bytes: snapshot.length };
        proof.validate()?;
        Ok(Self { file, parent, snapshot, object, proof })
    }

    pub(super) fn proof(&self) -> Result<SourceProof, CoreError> {
        self.unchanged()?;
        Ok(self.proof.clone())
    }

    pub(super) fn reopen_original(native: &NativeFiles, expected: &SourceProof) -> Result<Self, NativeError> {
        expected.validate()?;
        require_cold_entity(&expected.parent)?;
        require_cold_entity(&expected.entity)?;
        let reopened = Self::open(native, &decode_path(&expected.locator)?, &expected.object.object_id)?;
        if &reopened.proof != expected { return Err(NativeError::VersionConflict); }
        Ok(reopened)
    }

    fn unchanged(&self) -> Result<(), CoreError> {
        if self.file.snapshot().map_err(map_error)? != self.snapshot
            || entity(self.parent.snapshot().map_err(map_error)?).map_err(map_error)? != self.proof.parent {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl TransferSource for HeldSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.unchanged()?;
        Ok(SourceSnapshot { object: self.object.clone(), total_bytes: self.snapshot.length })
    }

    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        if object != &self.object { return Err(CoreError::Conflict); }
        self.unchanged()?;
        self.file.read_range(self.snapshot, offset, length).map_err(map_error)
    }
}

fn map_error(error: NativeError) -> CoreError {
    match error {
        NativeError::VersionConflict | NativeError::Conflict => CoreError::Conflict,
        NativeError::LimitExceeded => CoreError::LimitExceeded,
        _ => CoreError::SourceUnavailable,
    }
}
