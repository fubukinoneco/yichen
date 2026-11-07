use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use yichen_contracts::UnifiedTransferIdentity;
use yichen_file_native::{ObjectIdentity, ObjectSnapshot};
use yichen_transfer::core::CoreError;

const VERSION_PREFIX: &str = "cfa1-";
const ENCODED_ENTITY_BYTES: usize = 33;

#[derive(Clone, Copy)]
pub(super) struct StageLocator {
    pub(super) parent: ObjectIdentity,
    pub(super) parent_birth: i64,
    pub(super) file: ObjectIdentity,
    pub(super) file_birth: i64,
}

impl StageLocator {
    pub(super) fn new(parent: ObjectSnapshot, file: ObjectSnapshot) -> Result<Self, CoreError> {
        if !parent.directory || file.directory || file.length != 0 { return Err(CoreError::Conflict); }
        Ok(Self { parent: parent.identity, parent_birth: parent.creation_time,
            file: file.identity, file_birth: file.creation_time })
    }

    pub(super) fn version(&self) -> String {
        let mut bytes = Vec::with_capacity(ENCODED_ENTITY_BYTES * 2);
        encode_entity(&mut bytes, self.parent, self.parent_birth);
        encode_entity(&mut bytes, self.file, self.file_birth);
        format!("{VERSION_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    pub(super) fn parse(version: &str) -> Result<Self, CoreError> {
        let bytes = URL_SAFE_NO_PAD.decode(version.strip_prefix(VERSION_PREFIX).ok_or(CoreError::Conflict)?)
            .map_err(|_| CoreError::Conflict)?;
        if bytes.len() != ENCODED_ENTITY_BYTES * 2 { return Err(CoreError::Conflict); }
        let (parent, parent_birth) = decode_entity(&bytes[..ENCODED_ENTITY_BYTES])?;
        let (file, file_birth) = decode_entity(&bytes[ENCODED_ENTITY_BYTES..])?;
        let locator = Self { parent, parent_birth, file, file_birth };
        if locator.version() != version { return Err(CoreError::Conflict); }
        Ok(locator)
    }

    pub(super) fn check_parent(&self, snapshot: ObjectSnapshot) -> Result<(), CoreError> {
        if !snapshot.directory || snapshot.identity != self.parent || snapshot.creation_time != self.parent_birth {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    pub(super) fn check_file(&self, snapshot: ObjectSnapshot, max_bytes: u64) -> Result<(), CoreError> {
        if snapshot.directory || snapshot.identity != self.file || snapshot.creation_time != self.file_birth
            || snapshot.length > max_bytes { return Err(CoreError::Conflict); }
        Ok(())
    }
}

pub(super) fn staging_id(identity: &UnifiedTransferIdentity) -> Result<String, CoreError> {
    stage_id(identity, b"yichen.component-file-stage.v1", ".yichen-component-stage-")
}

pub(super) fn userdata_staging_id(identity: &UnifiedTransferIdentity) -> Result<String, CoreError> {
    stage_id(identity, b"yichen.component-userdata-stage.v1", ".yichen-userdata-stage-")
}

fn stage_id(identity: &UnifiedTransferIdentity, namespace: &[u8], prefix: &str) -> Result<String, CoreError> {
    identity.validate().map_err(|_| CoreError::InvalidContract)?;
    let mut hash = Sha256::new();
    for part in [namespace, identity.source_id.as_bytes(),
        identity.transfer_id.as_bytes(), identity.idempotency_key.as_bytes()] {
        hash.update((part.len() as u64).to_be_bytes()); hash.update(part);
    }
    Ok(format!("{prefix}{:x}", hash.finalize()))
}

fn encode_entity(bytes: &mut Vec<u8>, identity: ObjectIdentity, birth: i64) {
    match identity {
        ObjectIdentity::WindowsFileId128 { volume, file_id } => {
            bytes.push(1); bytes.extend_from_slice(&volume.to_be_bytes()); bytes.extend_from_slice(&file_id);
        }
        ObjectIdentity::WindowsFileIndex64 { volume, file_index } => {
            bytes.push(2); bytes.extend_from_slice(&u64::from(volume).to_be_bytes());
            bytes.extend_from_slice(&file_index.to_be_bytes()); bytes.extend_from_slice(&[0; 8]);
        }
    }
    bytes.extend_from_slice(&birth.to_be_bytes());
}

fn decode_entity(bytes: &[u8]) -> Result<(ObjectIdentity, i64), CoreError> {
    if bytes.len() != ENCODED_ENTITY_BYTES { return Err(CoreError::Conflict); }
    let volume = u64::from_be_bytes(bytes[1..9].try_into().map_err(|_| CoreError::Conflict)?);
    let identity = match bytes[0] {
        1 if volume != 0 && bytes[9..25] != [0; 16] => ObjectIdentity::WindowsFileId128 {
            volume, file_id: bytes[9..25].try_into().map_err(|_| CoreError::Conflict)?,
        },
        2 if volume != 0 && volume <= u64::from(u32::MAX) && bytes[9..17] != [0; 8] && bytes[17..25] == [0; 8] => {
            ObjectIdentity::WindowsFileIndex64 { volume: volume as u32,
                file_index: u64::from_be_bytes(bytes[9..17].try_into().map_err(|_| CoreError::Conflict)?) }
        }
        _ => return Err(CoreError::Conflict),
    };
    Ok((identity, i64::from_be_bytes(bytes[25..33].try_into().map_err(|_| CoreError::Conflict)?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opaque_locator_preserves_identity_width_and_birth_without_a_path() {
        for file in [ObjectIdentity::WindowsFileId128 { volume: 2, file_id: [3; 16] },
            ObjectIdentity::WindowsFileIndex64 { volume: 2, file_index: 3 }] {
            let locator = StageLocator { parent: ObjectIdentity::WindowsFileId128 { volume: 2, file_id: [1; 16] },
                parent_birth: -7, file, file_birth: 19 };
            let version = locator.version();
            assert!(version.len() <= 128 && !version.contains(['/', '\\', ':']));
            let restored = StageLocator::parse(&version).unwrap();
            assert_eq!(restored.parent, locator.parent);
            assert_eq!(restored.file, file);
            assert_eq!(restored.parent_birth, -7);
            assert_eq!(restored.file_birth, 19);
        }
        assert!(StageLocator::parse("I:/not-a-locator").is_err());
    }
}
