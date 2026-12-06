use crate::{binary_io, wire::Snapshot};
use serde::{Deserialize, Serialize};
use yichen_file_native::{
    MoveDirectoryMetadata, MoveDirectoryStageProof, MoveFileExtendedAttribute, NativeError,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribute {
    flags: u8,
    name: Vec<u8>,
    value: Vec<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    source: Snapshot,
    last_access_time: i64,
    extended_attributes: Vec<Attribute>,
}

pub(crate) fn encode(value: &MoveDirectoryMetadata) -> Result<(Vec<u8>, [u8; 32]), NativeError> {
    let digest = value.digest()?;
    let bytes = serde_json::to_vec(&Metadata {
        source: value.source.into(),
        last_access_time: value.last_access_time,
        extended_attributes: value
            .extended_attributes
            .iter()
            .map(|ea| Attribute {
                flags: ea.flags,
                name: ea.name.clone(),
                value: ea.value.clone(),
            })
            .collect(),
    })
    .map_err(|_| NativeError::Unavailable)?;
    if bytes.len() > binary_io::MAX_BYTES {
        return Err(NativeError::LimitExceeded);
    }
    Ok((bytes, digest))
}

pub(crate) fn decode(bytes: &[u8], digest: [u8; 32]) -> Result<MoveDirectoryMetadata, NativeError> {
    if bytes.is_empty() || bytes.len() > binary_io::MAX_BYTES {
        return Err(NativeError::LimitExceeded);
    }
    let value: Metadata = serde_json::from_slice(bytes).map_err(|_| NativeError::UnsafeObject)?;
    let result = MoveDirectoryMetadata {
        source: value.source.into(),
        last_access_time: value.last_access_time,
        extended_attributes: value
            .extended_attributes
            .into_iter()
            .map(|ea| MoveFileExtendedAttribute {
                flags: ea.flags,
                name: ea.name,
                value: ea.value,
            })
            .collect(),
    };
    if result.digest()? != digest {
        return Err(NativeError::VersionConflict);
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StageProof {
    pub snapshot: Snapshot,
    pub parent_dacl_sha256: [u8; 32],
}
impl From<MoveDirectoryStageProof> for StageProof {
    fn from(value: MoveDirectoryStageProof) -> Self {
        Self {
            snapshot: value.snapshot.into(),
            parent_dacl_sha256: value.parent_dacl_sha256,
        }
    }
}
impl StageProof {
    pub(crate) fn native(self) -> Result<MoveDirectoryStageProof, NativeError> {
        let snapshot: yichen_file_native::ObjectSnapshot = self.snapshot.into();
        if !snapshot.directory || snapshot.creation_time <= 0 || self.parent_dacl_sha256 == [0; 32]
        {
            return Err(NativeError::UnsafeObject);
        }
        Ok(MoveDirectoryStageProof {
            snapshot,
            parent_dacl_sha256: self.parent_dacl_sha256,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_file_native::{ObjectIdentity, ObjectSnapshot};

    fn metadata() -> MoveDirectoryMetadata {
        MoveDirectoryMetadata {
            source: ObjectSnapshot {
                identity: ObjectIdentity::WindowsFileId128 {
                    volume: 7,
                    file_id: [3; 16],
                },
                directory: true,
                length: 0,
                creation_time: 10,
                last_write_time: 11,
                change_time: 12,
                attributes: 0x10,
            },
            last_access_time: 13,
            extended_attributes: vec![MoveFileExtendedAttribute {
                flags: 0,
                name: b"YICHEN.DIR".to_vec(),
                value: b"exact-ea".to_vec(),
            }],
        }
    }

    #[test]
    fn directory_metadata_codec_is_bounded_exact_and_digest_bound() {
        let original = metadata();
        let (bytes, digest) = encode(&original).unwrap();
        assert_eq!(decode(&bytes, digest).unwrap(), original);
        assert_eq!(decode(&bytes, [0; 32]), Err(NativeError::VersionConflict));
        assert_eq!(decode(&[], digest), Err(NativeError::LimitExceeded));
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["host_path"] = "not-a-capability".into();
        assert_eq!(
            decode(&serde_json::to_vec(&value).unwrap(), digest),
            Err(NativeError::UnsafeObject)
        );
        let mut source_changed = original.clone();
        source_changed.source.creation_time += 1;
        assert_eq!(
            decode(&encode(&source_changed).unwrap().0, digest),
            Err(NativeError::VersionConflict)
        );
        let proof = StageProof {
            snapshot: original.source.into(),
            parent_dacl_sha256: [1; 32],
        };
        assert!(proof.native().is_ok());
        assert_eq!(
            StageProof {
                parent_dacl_sha256: [0; 32],
                ..proof
            }
            .native(),
            Err(NativeError::UnsafeObject)
        );
        let mut wrong = proof;
        wrong.snapshot.directory = false;
        assert_eq!(wrong.native(), Err(NativeError::UnsafeObject));
    }
}
