use crate::{FileError, RootContinuityEvidence, RootVolumeObservation, RootWindowsProvider,
    StoredDirectoryIdentityProof, StoredIdentity};
use serde::{Deserialize, Serialize};

pub(crate) fn new_private_directory_name() -> Result<String, FileError> {
    crate::token().map(|token| format!(".p-{token}"))
}

pub(crate) const SQL: &str = r#"
CREATE TABLE yichen_local_files.private_control_reservations (
 actor_binding text NOT NULL, operation_id text NOT NULL,
 root_id text NOT NULL REFERENCES yichen_local_files.roots(root_id),
 root_generation bigint NOT NULL CHECK(root_generation>0),
 parent_key text NOT NULL, slot_name text NOT NULL, binding_json jsonb NOT NULL,
 state text NOT NULL CHECK(state IN ('reserved','created','bound','refused')),
 PRIMARY KEY(actor_binding,operation_id), UNIQUE(parent_key,slot_name),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.effects(actor_binding,operation_id)
);
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReservationWire", into = "ReservationWire")]
pub(crate) struct PrivateControlReservation {
    pub location: PrivateControlLocation,
    pub parent: StoredDirectoryIdentityProof,
    pub name_utf16: Vec<u16>,
    pub created: Option<StoredDirectoryIdentityProof>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrivateControlLocation {
    BoundRoot { root_id: String, root_generation: u64 },
    NativeOwnerSelectedParent(StoredSelectedParent),
}

/// A host-private reopen candidate, never a root or a remote capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredSelectedParent {
    pub path_utf16: Vec<u16>,
    pub trusted_source_utf16: Vec<u16>,
    pub continuity: RootContinuityEvidence,
    pub entity: StoredDirectoryIdentityProof,
}

pub(crate) fn validate_continuity_evidence(evidence: &RootContinuityEvidence,
    identity: StoredIdentity, network: bool, source: &[u16]) -> Result<(), FileError> {
    if !matches!(evidence.version, 1 | 2) || evidence.scheme != identity.scheme_name()
        || evidence.directories.is_empty() || evidence.directories.len() > 512
        || evidence.directories[0].identity != identity
        || evidence.directories.iter().any(|part| part.creation_time <= 0
            || part.identity.scheme() != identity.scheme() || part.identity.volume() != identity.volume()) {
        return Err(FileError::StorageIntegrity);
    }
    match &evidence.provider {
        RootWindowsProvider::LocalKernelVolume if !network && evidence.version == 1
            && matches!(identity, StoredIdentity::WindowsFileId128 { .. }) => {}
        RootWindowsProvider::WindowsLanmanRedirector { remote_source_utf16 }
            if network && remote_source_utf16 == source => {}
        _ => return Err(FileError::StorageIntegrity),
    }
    if evidence.version == 1 {
        let filesystem = String::from_utf16(&evidence.filesystem_name_utf16)
            .map_err(|_| FileError::StorageIntegrity)?;
        if evidence.volume_observation.is_some() || evidence.volume_serial == 0
            || (!filesystem.eq_ignore_ascii_case("NTFS") && !(filesystem.eq_ignore_ascii_case("ReFS")
                && matches!(identity, StoredIdentity::WindowsFileId128 { .. })))
            || matches!(identity, StoredIdentity::WindowsFileIndex64 { volume, file_index }
                if volume != evidence.volume_serial || file_index == 0) {
            return Err(FileError::StorageIntegrity);
        }
    } else {
        if source.is_empty() || source.len() >= 32768 || source.contains(&0)
            || evidence.directories.iter().any(|part| match part.identity {
                StoredIdentity::WindowsFileId128 { volume, file_id } => volume == 0 || file_id == [0; 16],
                StoredIdentity::WindowsFileIndex64 { volume, file_index } => volume == 0 || file_index == 0,
            }) {
            return Err(FileError::StorageIntegrity);
        }
        match &evidence.volume_observation {
            Some(RootVolumeObservation::Available { filesystem_name_utf16, volume_serial, .. })
                if filesystem_name_utf16.len() <= 255 && !filesystem_name_utf16.contains(&0)
                    && filesystem_name_utf16 == &evidence.filesystem_name_utf16
                    && *volume_serial == evidence.volume_serial => {}
            Some(RootVolumeObservation::Unavailable { .. })
                if evidence.filesystem_name_utf16.is_empty() && evidence.volume_serial == 0 => {}
            _ => return Err(FileError::StorageIntegrity),
        }
    }
    Ok(())
}

impl StoredSelectedParent {
    pub(crate) fn validate(&self) -> Result<(), FileError> {
        if self.path_utf16.is_empty() || self.path_utf16.len() > 131_072
            || self.path_utf16.contains(&0) || self.trusted_source_utf16.is_empty()
            || self.trusted_source_utf16.len() > 131_072
            || self.trusted_source_utf16.contains(&0) || self.entity.creation_time <= 0
            || self.continuity.directories.first() != Some(&self.entity)
        {
            return Err(FileError::StorageIntegrity);
        }
        validate_continuity_evidence(&self.continuity, self.entity.identity,
            matches!(self.continuity.provider, RootWindowsProvider::WindowsLanmanRedirector { .. }),
            &self.trusted_source_utf16)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_parent: Option<StoredSelectedParent>,
    parent: StoredDirectoryIdentityProof,
    name_utf16: Vec<u16>,
    created: Option<StoredDirectoryIdentityProof>,
}
impl TryFrom<ReservationWire> for PrivateControlReservation {
    type Error = FileError;
    fn try_from(value: ReservationWire) -> Result<Self, FileError> {
        let location = match (value.root_id, value.root_generation, value.selected_parent) {
            (Some(root_id), Some(root_generation), None) if !root_id.is_empty() && root_generation > 0 =>
                PrivateControlLocation::BoundRoot { root_id, root_generation },
            (None, None, Some(proof)) => {
                proof.validate()?;
                if proof.entity != value.parent { return Err(FileError::StorageIntegrity); }
                PrivateControlLocation::NativeOwnerSelectedParent(proof)
            }
            _ => return Err(FileError::StorageIntegrity),
        };
        Ok(Self { location, parent: value.parent, name_utf16: value.name_utf16, created: value.created })
    }
}
impl From<PrivateControlReservation> for ReservationWire {
    fn from(value: PrivateControlReservation) -> Self {
        let (root_id, root_generation, selected_parent) = match value.location {
            PrivateControlLocation::BoundRoot { root_id, root_generation } =>
                (Some(root_id), Some(root_generation), None),
            PrivateControlLocation::NativeOwnerSelectedParent(proof) => (None, None, Some(proof)),
        };
        Self { root_id, root_generation, selected_parent, parent: value.parent,
            name_utf16: value.name_utf16, created: value.created }
    }
}

pub(crate) struct PrivateControlExclusion {
    pub parent: StoredIdentity,
    pub parent_birth: Option<i64>,
    pub name_utf16: Vec<u16>,
    pub identity: Option<StoredIdentity>,
    pub entity_birth: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_parent_v2_keeps_source_and_optional_evidence_typed_without_accepting_local_id64() {
        let identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 };
        let entity = StoredDirectoryIdentityProof { identity, creation_time: 1 };
        let proof = StoredSelectedParent { path_utf16: r"Z:\owned".encode_utf16().collect(),
            trusted_source_utf16: r"\\server\share".encode_utf16().collect(), entity,
            continuity: RootContinuityEvidence { version: 2, scheme: identity.scheme_name().into(),
                provider: RootWindowsProvider::WindowsLanmanRedirector { remote_source_utf16: r"\\server\share".encode_utf16().collect() },
                filesystem_name_utf16: vec![], volume_serial: 0,
                volume_observation: Some(RootVolumeObservation::Unavailable { windows_error: 50 }),
                directories: vec![entity], remote_protocol: crate::RootRemoteProtocolObservation::Unavailable { windows_error: 998 },
                session_encryption: None } };
        assert_eq!(proof.validate(), Ok(()));
        assert_eq!(serde_json::from_value::<StoredSelectedParent>(serde_json::to_value(&proof).unwrap()).unwrap(), proof);
        let mut invalid = proof.clone(); invalid.continuity.version = 1;
        assert_eq!(invalid.validate(), Err(FileError::StorageIntegrity));
        invalid = proof.clone(); invalid.continuity.provider = RootWindowsProvider::LocalKernelVolume;
        assert_eq!(invalid.validate(), Err(FileError::StorageIntegrity));
        invalid = proof.clone(); invalid.trusted_source_utf16 = vec![9];
        assert_eq!(invalid.validate(), Err(FileError::StorageIntegrity));
        invalid = proof; invalid.continuity.volume_observation = None;
        assert_eq!(invalid.validate(), Err(FileError::StorageIntegrity));
    }

    #[test]
    fn private_directory_names_keep_full_random_tokens_and_existing_reservations() {
        let compact = new_private_directory_name().unwrap();
        assert_eq!(compact.len(), 67);
        let token = compact.strip_prefix(".p-").unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')));
        let legacy = format!(".yichen-private-{}", "a".repeat(64));
        assert_eq!(legacy.len() - compact.len(), 13);
        for name in [legacy, compact] {
            let reservation = PrivateControlReservation {
                location: PrivateControlLocation::BoundRoot { root_id: "root-1".to_owned(), root_generation: 1 },
                parent: StoredDirectoryIdentityProof {
                    identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] }, creation_time: 1,
                },
                name_utf16: name.encode_utf16().collect(), created: None,
            };
            let encoded = serde_json::to_vec(&reservation).unwrap();
            assert_eq!(serde_json::from_slice::<PrivateControlReservation>(&encoded).unwrap(), reservation);
        }
    }
}
