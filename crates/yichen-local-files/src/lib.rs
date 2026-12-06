//! Persistent personal-file domain. Shared authorization is an injected port,
//! never a second permission database. Native effects belong to this owner.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};
use yichen_file_native::{NativeError, ObjectIdentity, ObjectSnapshot};

mod entity_effects;
mod overwrite_effects;
mod receiver_preparation;
mod selected_destination_storage;
mod receiver_lifecycle;
mod native_source_preparation;
mod native_transfer_request;
mod directory_publication;
mod directory_permission;
mod recycle_purge_schema;
mod cross_volume_move_schema;
mod navigation_shortcuts;
mod private_control;
mod read_diagnostics;
#[cfg(feature = "read-diagnostics")]
pub use read_diagnostics::{LocalFileReadObservation, observe_local_file_reads};
pub mod storage;
pub use storage::{PostgresLocalFileStore, local_files_migration_set};
pub use receiver_preparation::DownloadPreparationState;
#[cfg(windows)]
mod domain;
#[cfg(windows)]
mod native_backend;
#[cfg(windows)]
mod native_lifecycle;
#[cfg(windows)]
pub use native_lifecycle::LocalFileNativeLifecycle;
#[cfg(windows)]
pub use yichen_file_worker::{FileWorkerConfig, NativeWorkerSnapshot, ReadView as LocalFileReadView};
#[cfg(windows)]
pub use domain::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileError {
    InvalidRequest,
    Denied,
    NotFound,
    StaleReference,
    /// An owner display cap no longer proves its original physical location.
    BrowseLocationChanged,
    Conflict,
    Unavailable,
    SourceUnsupported,
    SourceUnavailable,
    StorageUnavailable,
    StorageIntegrity,
    /// Intake or queued completion is uncertain; this does not assert an OS effect.
    IntakeUncertain,
    EffectUncertain,
    LimitExceeded,
}
impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "local_files.{self:?}")
    }
}
impl std::error::Error for FileError {}
impl From<NativeError> for FileError {
    fn from(value: NativeError) -> Self {
        match value {
            NativeError::InvalidName => Self::InvalidRequest,
            NativeError::Conflict | NativeError::VersionConflict => Self::Conflict,
            NativeError::NotFound => Self::NotFound,
            NativeError::AccessDenied => Self::Denied,
            NativeError::EffectUncertain => Self::EffectUncertain,
            NativeError::LimitExceeded => Self::LimitExceeded,
            NativeError::UnsupportedIdentityProfile | NativeError::SourceUnsupported => Self::SourceUnsupported,
            NativeError::SourceUnavailable => Self::SourceUnavailable,
            _ => Self::Unavailable,
        }
    }
}

/// Supplied by authenticated local composition, never by a file RPC. The server
/// workspace must have been confirmed as belonging to this same local person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileHostBinding {
    pub owner_person_id: String,
    pub personal_workspace_id: String,
    pub shared_server_workspace_id: Option<String>,
}
impl LocalFileHostBinding {
    pub fn validate(&self) -> Result<(), FileError> {
        for value in [
            Some(self.owner_person_id.as_str()),
            Some(self.personal_workspace_id.as_str()),
            self.shared_server_workspace_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
                return Err(FileError::InvalidRequest);
            }
        }
        Ok(())
    }
    pub(crate) fn same_storage_owner(&self, other: &Self) -> bool {
        self.owner_person_id == other.owner_person_id
            && self.personal_workspace_id == other.personal_workspace_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileSharedSourceBinding {
    pub workspace_id: Option<String>,
    pub version: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredIdentity {
    WindowsFileId128 { volume: u64, file_id: [u8; 16] },
    WindowsFileIndex64 { volume: u32, file_index: u64 },
}
impl StoredIdentity {
    pub fn volume(self) -> u64 {
        ObjectIdentity::from(self).volume()
    }
    pub fn scheme(self) -> yichen_file_native::WindowsIdentityScheme {
        ObjectIdentity::from(self).scheme()
    }
    pub fn scheme_name(self) -> &'static str {
        match self {
            Self::WindowsFileId128 { .. } => "windows_file_id_128",
            Self::WindowsFileIndex64 { .. } => "windows_file_index_64",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyIdentity128 {
    volume: u64,
    file_id: [u8; 16],
}
#[derive(Serialize, Deserialize)]
enum Index64Tag {
    #[serde(rename = "windows_file_index_64")]
    WindowsFileIndex64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaggedIdentity64 {
    scheme: Index64Tag,
    volume: u32,
    file_index: u64,
}
impl Serialize for StoredIdentity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::WindowsFileId128 { volume, file_id } => {
                LegacyIdentity128 { volume, file_id }.serialize(serializer)
            }
            Self::WindowsFileIndex64 { volume, file_index } => TaggedIdentity64 {
                scheme: Index64Tag::WindowsFileIndex64,
                volume,
                file_index,
            }
            .serialize(serializer),
        }
    }
}
impl<'de> Deserialize<'de> for StoredIdentity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Legacy128(LegacyIdentity128),
            Tagged64(TaggedIdentity64),
        }
        Ok(match Raw::deserialize(deserializer)? {
            Raw::Legacy128(value) => Self::WindowsFileId128 {
                volume: value.volume,
                file_id: value.file_id,
            },
            Raw::Tagged64(value) => Self::WindowsFileIndex64 {
                volume: value.volume,
                file_index: value.file_index,
            },
        })
    }
}
impl From<ObjectIdentity> for StoredIdentity {
    fn from(value: ObjectIdentity) -> Self {
        match value {
            ObjectIdentity::WindowsFileId128 { volume, file_id } => {
                Self::WindowsFileId128 { volume, file_id }
            }
            ObjectIdentity::WindowsFileIndex64 { volume, file_index } => {
                Self::WindowsFileIndex64 { volume, file_index }
            }
        }
    }
}
impl From<StoredIdentity> for ObjectIdentity {
    fn from(value: StoredIdentity) -> Self {
        match value {
            StoredIdentity::WindowsFileId128 { volume, file_id } => {
                Self::WindowsFileId128 { volume, file_id }
            }
            StoredIdentity::WindowsFileIndex64 { volume, file_index } => {
                Self::WindowsFileIndex64 { volume, file_index }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSnapshot {
    pub identity: StoredIdentity,
    pub directory: bool,
    pub length: u64,
    pub creation_time: i64,
    pub last_write_time: i64,
    pub change_time: i64,
    pub attributes: u32,
}
impl From<ObjectSnapshot> for StoredSnapshot {
    fn from(value: ObjectSnapshot) -> Self {
        Self {
            identity: value.identity.into(),
            directory: value.directory,
            length: value.length,
            creation_time: value.creation_time,
            last_write_time: value.last_write_time,
            change_time: value.change_time,
            attributes: value.attributes,
        }
    }
}
impl From<StoredSnapshot> for ObjectSnapshot {
    fn from(value: StoredSnapshot) -> Self {
        Self {
            identity: value.identity.into(),
            directory: value.directory,
            length: value.length,
            creation_time: value.creation_time,
            last_write_time: value.last_write_time,
            change_time: value.change_time,
            attributes: value.attributes,
        }
    }
}

/// Host-only persistent facts. Never serialize this structure in a member reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootBinding {
    pub root_id: String,
    pub label: String,
    pub host_path_utf16: Vec<u16>,
    pub trusted_source_utf16: Vec<u16>,
    pub network: bool,
    pub identity: StoredIdentity,
    pub security_generation: u64,
    pub definition_version: u64,
    pub published: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_display_name: Option<String>,
    #[serde(default)]
    pub publication_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_publication: Option<RootPublicationPending>,
    pub private_control: Option<PrivateControlBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuity: Option<RootContinuityEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_quarantine: Option<RootIdentityQuarantine>,
    #[serde(default, skip_serializing_if = "RootSourceKind::is_legacy")]
    pub source_kind: RootSourceKind,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootSourceKind {
    #[default]
    LegacySubtree,
    MappedDrive,
}
impl RootSourceKind {
    fn is_legacy(&self) -> bool { *self == Self::LegacySubtree }
}
impl RootBinding {
    pub(crate) fn shared_confirmed(&self) -> bool {
        self.published && self.pending_publication.is_none()
    }
    pub(crate) fn shared_anchor(&self) -> String {
        let identity = identity_anchor(self.identity);
        if self.publication_epoch == 0 { identity }
        else { format!("rootpub:{:016x}:{identity}", self.publication_epoch) }
    }
    pub(crate) fn shared_name(&self) -> Result<String, FileError> {
        match &self.shared_display_name {
            Some(name) if !name.trim().is_empty() && name.chars().count() <= 128
                && !name.chars().any(char::is_control) => Ok(name.clone()),
            Some(_) => Err(FileError::StorageIntegrity),
            None => Ok("共享目录".into()),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootPublicationPending {
    pub actor_binding: String,
    pub operation_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateControlBinding {
    pub name_utf16: Vec<u16>,
    pub identity: StoredIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootContinuityEvidence {
    pub version: u8,
    pub scheme: String,
    pub provider: RootWindowsProvider,
    pub filesystem_name_utf16: Vec<u16>,
    pub volume_serial: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_observation: Option<RootVolumeObservation>,
    pub directories: Vec<StoredDirectoryIdentityProof>,
    pub remote_protocol: RootRemoteProtocolObservation,
    pub session_encryption: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum RootVolumeObservation {
    Available {
        filesystem_name_utf16: Vec<u16>,
        volume_serial: u32,
        flags: u32,
        maximum_component_length: u32,
    },
    Unavailable { windows_error: u32 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RootWindowsProvider {
    LocalKernelVolume,
    WindowsLanmanRedirector { remote_source_utf16: Vec<u16> },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredDirectoryIdentityProof {
    pub identity: StoredIdentity,
    pub creation_time: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RootRemoteProtocolObservation {
    Available {
        protocol: u32,
        major_version: u16,
        minor_version: u16,
        revision: u16,
        flags: u32,
    },
    Unavailable {
        windows_error: u32,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootIdentityQuarantine {
    pub version: u8,
    pub security_generation: u64,
    pub reason: RootIdentityContradiction,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootIdentityContradiction {
    SourceProviderChanged,
    EntityOrBirthChanged,
    AncestorChanged,
    ProfileChanged,
    UnsafeCurrentObject,
}

pub(crate) fn token() -> Result<String, FileError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| FileError::Unavailable)?;
    Ok(hex(&bytes))
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| {
            [
                DIGITS[(b >> 4) as usize] as char,
                DIGITS[(b & 15) as usize] as char,
            ]
        })
        .collect()
}
pub fn identity_anchor(identity: StoredIdentity) -> String {
    match identity {
        StoredIdentity::WindowsFileId128 { volume, file_id } => {
            format!("{volume:016x}{}", hex(&file_id))
        }
        StoredIdentity::WindowsFileIndex64 { volume, file_index } => {
            format!("win64:{volume:08x}{file_index:016x}")
        }
    }
}
pub fn object_revision(snapshot: StoredSnapshot) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(
        serde_json::to_vec(&snapshot).expect("fixed serializable scalar snapshot"),
    ))
}
