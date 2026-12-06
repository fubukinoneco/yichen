//! Finite metadata/proof codec for the original native move capabilities.
use crate::{binary_io, wire::Snapshot};
use serde::{Deserialize, Serialize};
use yichen_file_native::{MoveFileExtendedAttribute, MoveFileMetadata, MoveFileMetadataCheck,
    MoveFilePublicationProof, MoveFileRetirementProof, MoveFileStageMetadataProof, MoveFileStream,
    NativeError, NewFilePublication, ObjectSnapshot, WindowsIdentityScheme};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stream { name_utf16: Vec<u16>, offset: u64, length: u64 }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribute { flags: u8, name: Vec<u8>, value: Vec<u8> }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    source: Snapshot,
    last_access_time: i64,
    streams: Vec<Stream>,
    extended_attributes: Vec<Attribute>,
    total_bytes: u64,
}
impl From<&MoveFileMetadata> for Metadata {
    fn from(value: &MoveFileMetadata) -> Self {
        Self { source: value.source.into(), last_access_time: value.last_access_time,
            streams: value.streams.iter().map(|stream| Stream { name_utf16: stream.name_utf16.clone(),
                offset: stream.offset, length: stream.length }).collect(),
            extended_attributes: value.extended_attributes.iter().map(|attribute| Attribute {
                flags: attribute.flags, name: attribute.name.clone(), value: attribute.value.clone() }).collect(),
            total_bytes: value.total_bytes }
    }
}
impl From<Metadata> for MoveFileMetadata {
    fn from(value: Metadata) -> Self {
        Self { source: value.source.into(), last_access_time: value.last_access_time,
            streams: value.streams.into_iter().map(|stream| MoveFileStream { name_utf16: stream.name_utf16,
                offset: stream.offset, length: stream.length }).collect(),
            extended_attributes: value.extended_attributes.into_iter().map(|attribute| MoveFileExtendedAttribute {
                flags: attribute.flags, name: attribute.name, value: attribute.value }).collect(),
            total_bytes: value.total_bytes }
    }
}

pub(crate) fn encode_metadata(value: &MoveFileMetadata) -> Result<(Vec<u8>, [u8; 32]), NativeError> {
    let digest = value.digest()?;
    let bytes = serde_json::to_vec(&Metadata::from(value)).map_err(|_| NativeError::Unavailable)?;
    if bytes.len() > binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
    Ok((bytes, digest))
}
pub(crate) fn decode_metadata(bytes: &[u8], digest: [u8; 32], max_bytes: u64)
    -> Result<MoveFileMetadata, NativeError> {
    if bytes.is_empty() || bytes.len() > binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
    let value: MoveFileMetadata = serde_json::from_slice::<Metadata>(bytes)
        .map_err(|_| NativeError::UnsafeObject)?.into();
    if value.total_bytes > max_bytes { return Err(NativeError::LimitExceeded); }
    if value.digest()? != digest { return Err(NativeError::VersionConflict); }
    Ok(value)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StageProof { before: Snapshot, after: Snapshot, digest: [u8; 32] }
impl From<MoveFileStageMetadataProof> for StageProof {
    fn from(value: MoveFileStageMetadataProof) -> Self {
        Self { before: value.before.into(), after: value.after.into(), digest: value.source_metadata_digest }
    }
}
impl StageProof {
    pub(crate) fn native(self, metadata: &MoveFileMetadata) -> Result<MoveFileStageMetadataProof, NativeError> {
        let before: ObjectSnapshot = self.before.into();
        let after: ObjectSnapshot = self.after.into();
        if self.digest != metadata.digest()? || before.directory || after.directory || before.creation_time <= 0
            || before.identity != after.identity || before.identity.scheme() != WindowsIdentityScheme::WindowsFileId128
            || before.identity.volume() == metadata.source.identity.volume()
            || after.creation_time != metadata.source.creation_time || after.length != metadata.source.length
            || after.last_write_time != metadata.source.last_write_time || after.attributes != metadata.source.attributes {
            return Err(NativeError::UnsafeObject);
        }
        Ok(MoveFileStageMetadataProof { before, after, source_metadata_digest: self.digest })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MetadataCheck { Matched, Changed, Unavailable }
impl From<MoveFileMetadataCheck> for MetadataCheck {
    fn from(value: MoveFileMetadataCheck) -> Self {
        match value { MoveFileMetadataCheck::Matched => Self::Matched,
            MoveFileMetadataCheck::Changed => Self::Changed, MoveFileMetadataCheck::Unavailable => Self::Unavailable }
    }
}
impl From<MetadataCheck> for MoveFileMetadataCheck {
    fn from(value: MetadataCheck) -> Self {
        match value { MetadataCheck::Matched => Self::Matched,
            MetadataCheck::Changed => Self::Changed, MetadataCheck::Unavailable => Self::Unavailable }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetirementProof { recycled: Snapshot, metadata_check: MetadataCheck }
impl From<MoveFileRetirementProof> for RetirementProof {
    fn from(value: MoveFileRetirementProof) -> Self {
        Self { recycled: value.recycled.into(), metadata_check: value.metadata_check.into() }
    }
}
impl RetirementProof {
    pub(crate) fn native(self, original: ObjectSnapshot) -> Result<MoveFileRetirementProof, NativeError> {
        let recycled: ObjectSnapshot = self.recycled.into();
        if recycled.directory || recycled.identity != original.identity || recycled.creation_time != original.creation_time
            || matches!(self.metadata_check, MetadataCheck::Matched) && (recycled.length != original.length
                || recycled.last_write_time != original.last_write_time || recycled.attributes != original.attributes) {
            return Err(NativeError::UnsafeObject);
        }
        Ok(MoveFileRetirementProof { recycled, metadata_check: self.metadata_check.into() })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublicationProof {
    snapshot: Snapshot, dacl_sha256: [u8; 32], parent_dacl_sha256: [u8; 32], metadata_check: MetadataCheck,
}
impl From<MoveFilePublicationProof> for PublicationProof {
    fn from(value: MoveFilePublicationProof) -> Self {
        Self { snapshot: value.publication.snapshot.into(), dacl_sha256: value.publication.dacl_sha256,
            parent_dacl_sha256: value.publication.parent_dacl_sha256, metadata_check: value.metadata_check.into() }
    }
}
impl PublicationProof {
    pub(crate) fn native(self, expected: ObjectSnapshot) -> Result<MoveFilePublicationProof, NativeError> {
        let snapshot: ObjectSnapshot = self.snapshot.into();
        if snapshot.directory || snapshot.identity != expected.identity || snapshot.creation_time != expected.creation_time
            || self.dacl_sha256 == [0; 32] || self.parent_dacl_sha256 == [0; 32]
            || matches!(self.metadata_check, MetadataCheck::Matched) && (snapshot.length != expected.length
                || snapshot.last_write_time != expected.last_write_time || snapshot.attributes != expected.attributes) {
            return Err(NativeError::UnsafeObject);
        }
        Ok(MoveFilePublicationProof { publication: NewFilePublication { snapshot, dacl_sha256: self.dacl_sha256,
            parent_dacl_sha256: self.parent_dacl_sha256 }, metadata_check: self.metadata_check.into() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_file_native::ObjectIdentity;
    fn metadata() -> MoveFileMetadata {
        MoveFileMetadata { source: ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [3; 16] },
            directory: false, length: 67, creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x20 },
            last_access_time: 4, streams: vec![MoveFileStream { name_utf16: vec![], offset: 0, length: 67 },
                MoveFileStream { name_utf16: ":other:$DATA".encode_utf16().collect(), offset: 67, length: 4097 }],
            extended_attributes: vec![MoveFileExtendedAttribute { flags: 0x80, name: b"EA".to_vec(), value: vec![0, 255] }],
            total_bytes: 4164 }
    }
    #[test]
    fn manifest_body_preserves_named_streams_and_ea_and_rejects_forged_digest_or_bounds() {
        let original = metadata();
        let (body, digest) = encode_metadata(&original).unwrap();
        assert_eq!(decode_metadata(&body, digest, 4164).unwrap(), original);
        assert!(decode_metadata(&body, [0; 32], 4164).is_err());
        assert!(decode_metadata(&body, digest, 4163).is_err());
        let mut invalid: serde_json::Value = serde_json::from_slice(&body).unwrap();
        invalid["streams"][1]["offset"] = serde_json::json!(66);
        assert!(decode_metadata(&serde_json::to_vec(&invalid).unwrap(), digest, 4164).is_err());
        invalid = serde_json::from_slice(&body).unwrap();
        invalid["grant"] = serde_json::json!(true);
        assert!(decode_metadata(&serde_json::to_vec(&invalid).unwrap(), digest, 4164).is_err());
    }
}
