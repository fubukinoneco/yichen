use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ServerFileAction};

pub const LOCAL_FILE_MANAGER_SCHEMA_VERSION: u16 = 5;
pub const LOCAL_FILE_LIST_PAGE_MAX: u16 = 256;
pub const LOCAL_FILE_REMOTE_PAGE_MAX: u16 = 64;
pub const LOCAL_FILE_PREVIEW_MAX_BYTES: u32 = 65_536;
pub const LOCAL_FILE_SHORTCUT_LIMIT: usize = 5;

/// Pending acknowledges durable native handoff, not host-side release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileWindowCloseAck {
    pub closed: bool,
    pub pending: bool,
}

/// Private navigation metadata, never a published directory or an ACL target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileShortcutView {
    pub shortcut_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileShortcutSaveRequest {
    pub operation_id: String,
    pub directory_ref: String,
    pub expected_revision: String,
    pub display_name: String,
}
impl LocalFileShortcutSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        opaque("directory_ref", &self.directory_ref)?;
        opaque("expected_revision", &self.expected_revision)?;
        shortcut_operation(&self.operation_id)?;
        if self.display_name.trim().is_empty() || self.display_name.chars().count() > 128
            || self.display_name.chars().any(char::is_control) {
            return Err(ContractValidationError::new("display_name", "invalid shortcut name"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileShortcutDeleteRequest {
    pub operation_id: String,
    pub shortcut_id: String,
}
impl LocalFileShortcutDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        shortcut_operation(&self.operation_id)?;
        opaque("shortcut_id", &self.shortcut_id)
    }
}

fn shortcut_operation(operation: &str) -> Result<(), ContractValidationError> {
    if operation.is_empty() || operation.len() > 128
        || !operation.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c)) {
        return Err(ContractValidationError::new("operation_id", "invalid shortcut operation"));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileRootKind {
    LocalVolume,
    ConnectedNetwork,
    LogicalDrive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileEntryKind {
    Directory,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileAvailability {
    Available,
    Unchecked,
    Unavailable,
}

/// `local_files_roots` supplies temporary This PC choices; owner-only
/// `local_files_known_roots` supplies persistent bound IDs. Keep those response
/// states distinct and never derive a binding by matching display labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileRootView {
    pub root_id: String,
    pub label: String,
    pub kind: LocalFileRootKind,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub security_generation: u64,
    pub availability: LocalFileAvailability,
    pub entry_ref: Option<String>,
    pub supported_actions: Vec<ServerFileAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileEntryView {
    pub entry_ref: String,
    pub display_name: String,
    pub kind: LocalFileEntryKind,
    pub revision: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub byte_length: Option<u64>,
    pub allowed_actions: Vec<ServerFileAction>,
    /// Current control-mutation support, not A1 grants or transfer permissions.
    /// Absence is unknown; an empty array is explicitly unsupported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub mutation_actions: Option<Vec<ServerFileAction>>,
    /// A signed display observation, not an action or transfer capability.
    /// Native-owner consumers qualify it in the same live browse generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub display_selector: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileQualificationRequest {
    pub selectors: Vec<String>,
}

/// One result per requested selector, in request order. A denied or changed observation
/// contains no operational reference, grant, or mutation capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalFileQualificationOutcome {
    Qualified {
        /// Version of the signed display observation, not the operational entity.
        observed_revision: String,
        entry: LocalFileEntryView,
    },
    Denied { display_selector: String },
    Changed { display_selector: String },
}
impl LocalFileQualificationRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.selectors.is_empty() || self.selectors.len() > 64
            || self.selectors.iter().any(|value| value.is_empty() || value.len() > 8192
                || !value.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'.')) {
            return Err(ContractValidationError::new("selectors", "must be a bounded display qualification batch"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileListRequest {
    pub directory_ref: String,
    pub cursor: Option<String>,
    pub page_size: u16,
}

impl LocalFileListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        opaque("directory_ref", &self.directory_ref)?;
        if let Some(cursor) = &self.cursor {
            opaque("cursor", cursor)?;
        }
        if self.page_size == 0 || self.page_size > LOCAL_FILE_LIST_PAGE_MAX {
            return Err(ContractValidationError::new(
                "page_size",
                "is outside the bounded page limit",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileListPage {
    pub directory_ref: String,
    pub revision: String,
    pub entries: Vec<LocalFileEntryView>,
    pub next_cursor: Option<String>,
    /// Only the current, actually qualified bookmark supplies this metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub resolved_root: Option<LocalFileRootView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalFileMutation {
    CreateFile {
        parent_ref: String,
        name: String,
    },
    Mkdir {
        parent_ref: String,
        name: String,
    },
    MoveRename {
        source_ref: String,
        expected_revision: String,
        parent_ref: String,
        name: String,
    },
    Delete {
        entry_ref: String,
        expected_revision: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileMutationRequest {
    pub operation_id: String,
    pub mutation: LocalFileMutation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileEffectState {
    Prepared,
    EffectStarted,
    BackupMoved,
    Applied,
    /// Known destination publication with the original source still retained.
    /// This terminal result never authorizes automatic continuation.
    Partial,
    /// The original default-stream bytes were verified restored. The requested
    /// operation failed; its entity revision/timestamps may have changed.
    Restored,
    Rejected,
    ReconcileRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileEffectFailure {
    InvalidRequest,
    NotFound,
    StaleReference,
    Conflict,
    Denied,
    Unavailable,
    LimitExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileEffectReceipt {
    pub operation_id: String,
    pub state: LocalFileEffectState,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub accepted_sequence: Option<u64>,
    #[serde(default)]
    pub failure: Option<LocalFileEffectFailure>,
    pub entry: Option<LocalFileEntryView>,
    pub recycle_id: Option<String>,
}

/// The original mutation receipt plus a confirmed acceptance in the existing
/// canonical transfer journal. Prepared native staging alone is not accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct LocalFileMutationSubmission {
    #[serde(flatten)]
    #[cfg_attr(feature = "typescript", ts(flatten))]
    pub effect: LocalFileEffectReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub accepted_transfer: Option<crate::TransferTaskStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePublishDirectoryRequest {
    pub operation_id: String,
    pub directory_ref: String,
    pub expected_revision: String,
    pub display_name: String,
}
impl LocalFilePublishDirectoryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        opaque("directory_ref", &self.directory_ref)?;
        opaque("expected_revision", &self.expected_revision)?;
        if self.operation_id.is_empty() || self.operation_id.len() > 128
            || !self.operation_id.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
            || self.display_name.trim().is_empty() || self.display_name.chars().count() > 128
            || self.display_name.chars().any(char::is_control)
        {
            return Err(ContractValidationError::new("publication", "invalid operation or display name"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectoryTarget {
    pub root_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub root_security_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub definition_version: u64,
    pub directory_anchor: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileDirectoryCatalogState { Pending, Confirmed, Retired }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectoryPublicationReceipt {
    pub effect: LocalFileEffectReceipt,
    pub catalog_state: LocalFileDirectoryCatalogState,
    pub target: Option<LocalFileDirectoryTarget>,
}

/// A native owner registers one proved directory as a rule target. Registration
/// neither publishes a subtree nor grants any member an action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectoryBindingRequest {
    pub operation_id: String,
    pub directory_ref: String,
    pub expected_revision: String,
    pub display_name: String,
}
impl LocalFileDirectoryBindingRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        LocalFilePublishDirectoryRequest {
            operation_id: self.operation_id.clone(), directory_ref: self.directory_ref.clone(),
            expected_revision: self.expected_revision.clone(), display_name: self.display_name.clone(),
        }.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectoryBindingReceipt {
    pub effect: LocalFileEffectReceipt,
    pub catalog_state: LocalFileDirectoryCatalogState,
    pub target: Option<LocalFileDirectoryTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFileDirectorySharingAction { Stop, Restore }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectorySharingRequest {
    pub operation_id: String,
    pub directory_ref: String,
    pub expected_revision: String,
    pub action: LocalFileDirectorySharingAction,
}
impl LocalFileDirectorySharingRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        logical_identifier("operation_id", &self.operation_id)?;
        opaque("directory_ref", &self.directory_ref)?;
        opaque("expected_revision", &self.expected_revision)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectorySharingReceipt {
    pub effect: LocalFileEffectReceipt,
    pub catalog_state: LocalFileDirectoryCatalogState,
    pub stopped: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sharing_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectoryTargetsRequest {
    pub after: Option<String>,
    pub page_size: u16,
}
impl LocalFileDirectoryTargetsRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.page_size == 0 || self.page_size > LOCAL_FILE_LIST_PAGE_MAX
            || self.after.as_ref().is_some_and(|key| key.len() > 132
                || !(key.starts_with("a:") || key.starts_with("r:"))
                || !key.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c)))
        {
            return Err(ContractValidationError::new("targets", "invalid bounded page"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileDirectoryTargetsPage {
    pub targets: Vec<LocalFileDirectoryTarget>,
    pub next_after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileEnterPublishedDirectoryRequest {
    pub directory_anchor: String,
}

/// A bookmark identifies a registered location, never a path or capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalFilePublishedEntrySelector {
    Root {
        root_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        security_generation: u64,
    },
    Directory { directory_anchor: String },
}
impl LocalFilePublishedEntrySelector {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Root { root_id, security_generation } => {
                logical_identifier("root_id", root_id)?;
                if *security_generation == 0 || *security_generation > i64::MAX as u64 {
                    return Err(ContractValidationError::new("security_generation", "invalid root generation"));
                }
            }
            Self::Directory { directory_anchor } => {
                let parts: Vec<_> = directory_anchor.split(':').collect();
                if parts.len() != 3 || parts[0] != "loc" || parts[1].len() != 64 || parts[2].len() != 16
                    || !parts[1].bytes().chain(parts[2].bytes()).all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                    || u64::from_str_radix(parts[2], 16).ok().is_none_or(|revision| revision == 0 || revision > i64::MAX as u64)
                {
                    return Err(ContractValidationError::new("directory_anchor", "invalid directory binding identifier"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePublishedEntry {
    pub selector: LocalFilePublishedEntrySelector,
    pub display_name: String,
    pub availability: LocalFileAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePublishedEntriesRequest {
    pub after: Option<String>,
    pub page_size: u16,
}
impl LocalFilePublishedEntriesRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        LocalFileDirectoryTargetsRequest { after: self.after.clone(), page_size: self.page_size }.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePublishedEntriesPage {
    pub entries: Vec<LocalFilePublishedEntry>,
    pub next_after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileEnterPublishedEntryRequest {
    pub selector: LocalFilePublishedEntrySelector,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePublishRootRequest {
    pub operation_id: String,
    pub root_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub shared_display_name: String,
}
impl LocalFilePublishRootRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        logical_identifier("operation_id", &self.operation_id)?;
        LocalFilePublishedEntrySelector::Root { root_id: self.root_id.clone(), security_generation: self.expected_generation }.validate()?;
        if self.shared_display_name.trim().is_empty() || self.shared_display_name.chars().count() > 128
            || self.shared_display_name.chars().any(char::is_control)
        {
            return Err(ContractValidationError::new("shared_display_name", "invalid public display name"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileRootPublicationReceipt {
    pub effect: LocalFileEffectReceipt,
    pub catalog_state: LocalFileDirectoryCatalogState,
    pub target: Option<LocalFileDirectoryTarget>,
}

/// Backend-issued view namespace. This is neither an actor nor a path grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileViewLease {
    pub view_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_generation: u64,
}
impl LocalFileViewLease {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        opaque("view_ref", &self.view_ref)?;
        if self.page_generation == 0 { return Err(ContractValidationError::new("page_generation", "must be positive")); }
        Ok(())
    }
}

/// Current owner-native browse intent, not a picker or remote transfer locator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileMediaSourceOpenRequest {
    pub component_id: String,
    pub instance_id: String,
    pub view: LocalFileViewLease,
    pub entry_ref: String,
    pub expected_revision: String,
    pub kind: crate::MediaSourceKind,
}
impl LocalFileMediaSourceOpenRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        crate::validation::validate_namespace("component_id", &self.component_id)?;
        crate::validation::validate_identifier("instance_id", &self.instance_id)?;
        self.view.validate()?;
        opaque("entry_ref", &self.entry_ref)?;
        opaque("expected_revision", &self.expected_revision)
    }
}

#[cfg(test)]
mod local_media_source_contract_tests {
    use super::*;
    #[test]
    fn local_media_source_open_requires_native_browse_locators_and_rejects_extra_authority() {
        let request = LocalFileMediaSourceOpenRequest {
            component_id: "yichen.music_player".into(), instance_id: "music-instance-01".into(),
            view: LocalFileViewLease { view_ref: "c".repeat(64), page_generation: 2 },
            entry_ref: "a".repeat(64), expected_revision: "b".repeat(64), kind: crate::MediaSourceKind::Audio,
        };
        assert!(request.validate().is_ok());
        let mut invalid = request.clone();
        invalid.entry_ref = "C:\\Users\\owner\\track.mp3".into();
        assert!(invalid.validate().is_err());
        invalid = request.clone();
        invalid.view.page_generation = 0;
        assert!(invalid.validate().is_err());
        let mut wire = serde_json::to_value(&request).expect("wire");
        wire["actor"] = serde_json::json!({"kind":"local_owner"});
        assert!(serde_json::from_value::<LocalFileMediaSourceOpenRequest>(wire).is_err());
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFileViewDirectory {
    pub view: LocalFileViewLease,
    pub directory: LocalFileEntryView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub resolved_root: Option<LocalFileRootView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LocalFilePublicationKind { Root, Directory, DirectoryStop, DirectoryRestore, DirectoryBinding }

/// Owner-only original operations awaiting catalog confirmation. These are not
/// browse capabilities, a generic file history, or instructions to replay effects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePendingPublication {
    pub kind: LocalFilePublicationKind,
    pub operation_id: String,
    pub display_name: String,
    pub effect_state: LocalFileEffectState,
    /// Unchecked means the persisted binding is current, not that it is online.
    pub availability: LocalFileAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePendingPublicationsRequest {
    pub after: Option<String>,
    pub page_size: u16,
}
impl LocalFilePendingPublicationsRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.page_size == 0 || self.page_size > 256 {
            return Err(ContractValidationError::new("page_size", "must be 1..=256"));
        }
        if let Some(after) = &self.after { logical_identifier("after", after)?; }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct LocalFilePendingPublicationsPage {
    pub pending: Vec<LocalFilePendingPublication>,
    pub next_after: Option<String>,
}

fn logical_identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 128
        || !value.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
    {
        return Err(ContractValidationError::new(field, "must be a logical identifier"));
    }
    Ok(())
}

pub(crate) fn opaque(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ContractValidationError::new(
            field,
            "must be an opaque reference",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn denied_qualification_has_no_authority_and_rejects_extra_fields() {
        let denied = LocalFileQualificationOutcome::Denied { display_selector: "aa.bb".into() };
        let wire = serde_json::to_value(&denied).unwrap();
        assert_eq!(wire, serde_json::json!({ "status": "denied", "display_selector": "aa.bb" }));
        assert_eq!(serde_json::from_value::<LocalFileQualificationOutcome>(wire.clone()).unwrap(), denied);
        for key in ["entry", "entry_ref", "allowed_actions", "mutation_actions", "observed_revision"] {
            let mut injected = wire.clone(); injected[key] = serde_json::json!([]);
            assert!(serde_json::from_value::<LocalFileQualificationOutcome>(injected).is_err(), "{key}");
        }
        let legacy = serde_json::json!({ "entry_ref": "a".repeat(64), "display_name": "file", "kind": "file",
            "revision": "b".repeat(64), "byte_length": 0, "allowed_actions": ["list"], "display_selector": "aa.bb" });
        let qualified = LocalFileQualificationOutcome::Qualified {
            observed_revision: "c".repeat(64), entry: serde_json::from_value(legacy.clone()).unwrap() };
        assert_eq!(serde_json::to_value(qualified).unwrap(), serde_json::json!({
            "status": "qualified", "observed_revision": "c".repeat(64), "entry": legacy }));
        assert!(serde_json::from_value::<LocalFileQualificationOutcome>(serde_json::json!({
            "status": "qualified", "entry": legacy })).is_err());
    }
    #[test]
    fn changed_qualification_has_no_authority_and_rejects_extra_fields() {
        let changed = LocalFileQualificationOutcome::Changed { display_selector: "aa.bb".into() };
        let wire = serde_json::json!({ "status": "changed", "display_selector": "aa.bb" });
        assert_eq!(serde_json::to_value(&changed).unwrap(), wire);
        assert_eq!(serde_json::from_value::<LocalFileQualificationOutcome>(wire.clone()).unwrap(), changed);
        for key in ["entry", "entry_ref", "allowed_actions", "mutation_actions", "observed_revision", "preview", "transfer"] {
            let mut injected = wire.clone(); injected[key] = serde_json::json!([]);
            assert!(serde_json::from_value::<LocalFileQualificationOutcome>(injected).is_err(), "{key}");
        }
    }
    #[test]
    fn display_qualification_is_optional_metadata_and_has_a_finite_batch_contract() {
        let old = serde_json::json!({ "entry_ref": "a".repeat(64), "display_name": "file", "kind": "file",
            "revision": "b".repeat(64), "byte_length": 0, "allowed_actions": ["list"] });
        let mut entry: LocalFileEntryView = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(entry.display_selector, None);
        assert_eq!(serde_json::to_value(&entry).unwrap(), old);
        entry.display_selector = Some(format!("aa.{}", "b".repeat(64)));
        assert_eq!(serde_json::from_value::<LocalFileEntryView>(serde_json::to_value(&entry).unwrap()).unwrap(), entry);
        assert!(LocalFileQualificationRequest { selectors: vec![] }.validate().is_err());
        assert!(LocalFileQualificationRequest { selectors: vec!["aa.bb".into(); 64] }.validate().is_ok());
        assert!(LocalFileQualificationRequest { selectors: vec!["aa.bb".into(); 65] }.validate().is_err());
        assert!(LocalFileQualificationRequest { selectors: vec!["C:\\secret".into()] }.validate().is_err());
    }
    #[test]
    fn file_window_shortcuts_are_private_proofs_and_pending_is_not_host_closed() {
        let request = LocalFileShortcutSaveRequest { operation_id: "shortcut.save.1".into(),
            directory_ref: "a".repeat(64), expected_revision: "b".repeat(64), display_name: "Work".into() };
        request.validate().unwrap();
        let mut wire = serde_json::to_value(&request).unwrap();
        wire["path"] = serde_json::json!("C:\\other");
        assert!(serde_json::from_value::<LocalFileShortcutSaveRequest>(wire).is_err());
        let mut invalid = request;
        invalid.directory_ref = "C:\\other".into();
        assert!(invalid.validate().is_err());
        let pending = LocalFileWindowCloseAck { closed: false, pending: true };
        assert_eq!(serde_json::to_value(pending).unwrap(), serde_json::json!({"closed":false,"pending":true}));
        assert_eq!(LOCAL_FILE_SHORTCUT_LIMIT, 5);
    }

    #[test]
    fn mutation_support_is_optional_and_does_not_rewrite_authorization_facts() {
        let old = serde_json::json!({"entry_ref":"a".repeat(64),"display_name":"directory",
            "kind":"directory","revision":"b".repeat(64),"byte_length":null,
            "allowed_actions":["create_file","move_rename"]});
        let legacy: LocalFileEntryView = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(legacy.mutation_actions, None);
        assert_eq!(serde_json::to_value(&legacy).unwrap(), old);
        for support in [Vec::new(), vec![ServerFileAction::CreateFile, ServerFileAction::Mkdir]] {
            let entry = LocalFileEntryView { mutation_actions: Some(support.clone()), ..legacy.clone() };
            let wire = serde_json::to_value(&entry).unwrap();
            assert_eq!(wire["allowed_actions"], old["allowed_actions"]);
            assert_eq!(wire["mutation_actions"], serde_json::to_value(&support).unwrap());
            assert_eq!(serde_json::from_value::<LocalFileEntryView>(wire).unwrap(), entry);
        }
        let mut explicit_unknown = old;
        explicit_unknown["mutation_actions"] = serde_json::Value::Null;
        assert_eq!(serde_json::from_value::<LocalFileEntryView>(explicit_unknown).unwrap().mutation_actions, None);
    }
    #[test]
    fn resolved_root_is_optional_and_never_invented_for_earlier_browse_replies() {
        let page = serde_json::json!({
            "directory_ref": "a".repeat(64), "revision": "b".repeat(64),
            "entries": [], "next_cursor": null
        });
        let legacy: LocalFileListPage = serde_json::from_value(page.clone()).unwrap();
        assert_eq!(legacy.resolved_root, None);
        assert!(serde_json::to_value(legacy).unwrap().get("resolved_root").is_none());
        let directory = serde_json::json!({
            "view": {"view_ref": "c".repeat(64), "page_generation": 1},
            "directory": {"entry_ref": "a".repeat(64), "display_name": "Current",
                "kind": "directory", "revision": "b".repeat(64),
                "byte_length": null, "allowed_actions": ["list"]}
        });
        let legacy: LocalFileViewDirectory = serde_json::from_value(directory.clone()).unwrap();
        assert_eq!(legacy.resolved_root, None);
        assert!(serde_json::to_value(legacy).unwrap().get("resolved_root").is_none());
        let root = serde_json::json!({
            "root_id": "actual-root", "label": "Current root", "kind": "local_volume",
            "security_generation": 7, "availability": "available", "entry_ref": null,
            "supported_actions": ["list"]
        });
        let mut resolved_page = page;
        resolved_page["resolved_root"] = root.clone();
        let resolved: LocalFileListPage = serde_json::from_value(resolved_page).unwrap();
        assert_eq!(resolved.resolved_root.as_ref().unwrap().security_generation, 7);
        assert_eq!(serde_json::to_value(resolved).unwrap()["resolved_root"], root);
        let mut resolved_directory = directory;
        resolved_directory["resolved_root"] = root.clone();
        let resolved: LocalFileViewDirectory = serde_json::from_value(resolved_directory).unwrap();
        assert_eq!(resolved.resolved_root.as_ref().unwrap().entry_ref, None);
        assert_eq!(serde_json::to_value(resolved).unwrap()["resolved_root"], root);
    }
    #[test]
    fn published_bookmark_and_root_publication_contracts_are_logical_not_paths() {
        let root = LocalFilePublishedEntrySelector::Root { root_id: "root-fixture".into(), security_generation: 3 };
        let child = LocalFilePublishedEntrySelector::Directory { directory_anchor: format!("loc:{}:{:016x}", "a".repeat(64), 1) };
        for selector in [root, child] {
            assert!(selector.validate().is_ok());
            let value = serde_json::to_value(&selector).unwrap();
            assert_eq!(serde_json::from_value::<LocalFilePublishedEntrySelector>(value.clone()).unwrap(), selector);
            let mut invalid = value; invalid["path"] = "I:\\private".into();
            assert!(serde_json::from_value::<LocalFilePublishedEntrySelector>(invalid).is_err());
        }
        assert!(LocalFilePublishedEntrySelector::Root { root_id: "I:\\private".into(), security_generation: 3 }.validate().is_err());
        assert!(LocalFilePublishedEntrySelector::Directory { directory_anchor: format!("dir:{}:{:016x}", "a".repeat(64), 0) }.validate().is_err());
        assert!(LocalFilePublishedEntrySelector::Directory { directory_anchor: format!("dir:{}:{:016x}", "a".repeat(64), 1) }.validate().is_err());
        assert!(LocalFilePublishedEntrySelector::Directory { directory_anchor: format!("loc:{}:ffffffffffffffff", "a".repeat(64)) }.validate().is_err());
        let publication = LocalFilePublishRootRequest { operation_id: "publish.root".into(), root_id: "root-fixture".into(),
            expected_generation: 3, shared_display_name: "Shared root".into() };
        assert!(publication.validate().is_ok());
        let mut missing = publication.clone(); missing.shared_display_name = " ".into();
        assert!(missing.validate().is_err());
        let mut value = serde_json::to_value(&publication).unwrap(); value["source"] = "I:\\private".into();
        assert!(serde_json::from_value::<LocalFilePublishRootRequest>(value).is_err());
        assert_eq!(LOCAL_FILE_REMOTE_PAGE_MAX, 64);
        assert!(LocalFilePublishedEntriesRequest { after: None, page_size: 256 }.validate().is_ok());
        assert!(LocalFilePublishedEntriesRequest { after: None, page_size: 257 }.validate().is_err());
        let pending = LocalFileRootPublicationReceipt { effect: LocalFileEffectReceipt {
            operation_id: publication.operation_id, state: LocalFileEffectState::Applied, accepted_sequence: Some(2),
            failure: None, entry: None, recycle_id: None }, catalog_state: LocalFileDirectoryCatalogState::Pending, target: None };
        let value = serde_json::to_value(&pending).unwrap();
        assert_eq!(value["effect"]["state"], "applied"); assert_eq!(value["catalog_state"], "pending");
        assert_eq!(serde_json::from_value::<LocalFileRootPublicationReceipt>(value).unwrap(), pending);
        let operations = LocalFilePendingPublicationsPage { pending: vec![LocalFilePendingPublication {
            kind: LocalFilePublicationKind::Root, operation_id: pending.effect.operation_id,
            display_name: "Public root".into(), effect_state: LocalFileEffectState::Applied,
            availability: LocalFileAvailability::Unchecked }], next_after: None };
        assert_eq!(serde_json::from_value::<LocalFilePendingPublicationsPage>(serde_json::to_value(&operations).unwrap()).unwrap(), operations);
        assert!(LocalFilePendingPublicationsRequest { after: Some("root.publish".into()), page_size: 256 }.validate().is_ok());
        assert!(LocalFilePendingPublicationsRequest { after: Some("I:\\private".into()), page_size: 1 }.validate().is_err());
        assert!(LocalFilePendingPublicationsRequest { after: None, page_size: 257 }.validate().is_err());
    }
    #[test]
    fn deferred_logical_drive_keeps_existing_wire_values_and_unknown_qualification() {
        assert_eq!(LOCAL_FILE_MANAGER_SCHEMA_VERSION, 5);
        for (kind, wire) in [(LocalFileRootKind::LocalVolume, "local_volume"),
            (LocalFileRootKind::ConnectedNetwork, "connected_network"), (LocalFileRootKind::LogicalDrive, "logical_drive")] {
            assert_eq!(serde_json::to_value(kind).unwrap(), wire);
            assert_eq!(serde_json::from_value::<LocalFileRootKind>(serde_json::json!(wire)).unwrap(), kind);
        }
        let view = LocalFileRootView { root_id: "a".repeat(64), label: "I:\\".into(), kind: LocalFileRootKind::LogicalDrive,
            security_generation: 0, availability: LocalFileAvailability::Unchecked, entry_ref: None, supported_actions: Vec::new() };
        let encoded = serde_json::to_value(&view).unwrap();
        assert_eq!(serde_json::from_value::<LocalFileRootView>(encoded).unwrap(), view);
        assert!(serde_json::from_str::<LocalFileRootKind>("\"unrecognized\"").is_err());
    }
    #[test]
    fn directory_publication_accepts_only_opaque_owner_selection_and_explicit_catalog_confirmation() {
        let request = LocalFilePublishDirectoryRequest { operation_id: "publish.child".into(),
            directory_ref: "a".repeat(64), expected_revision: "b".repeat(64), display_name: "Shared child".into() };
        assert!(request.validate().is_ok());
        let mut invalid = request.clone(); invalid.directory_ref = "I:\\Users".into();
        assert!(invalid.validate().is_err());
        let mut value = serde_json::to_value(&request).unwrap(); value["path"] = "I:\\Users".into();
        assert!(serde_json::from_value::<LocalFilePublishDirectoryRequest>(value).is_err());
        let receipt = LocalFileDirectoryPublicationReceipt {
            effect: LocalFileEffectReceipt { operation_id: request.operation_id, state: LocalFileEffectState::Applied,
                accepted_sequence: Some(1), failure: None, entry: None, recycle_id: None },
            catalog_state: LocalFileDirectoryCatalogState::Pending, target: None,
        };
        let value = serde_json::to_value(&receipt).unwrap();
        assert_eq!(value["effect"]["state"], "applied"); assert_eq!(value["catalog_state"], "pending");
        assert_eq!(serde_json::from_value::<LocalFileDirectoryPublicationReceipt>(value).unwrap(), receipt);
        assert!(LocalFileDirectoryTargetsRequest { after: None, page_size: 0 }.validate().is_err());
    }
    #[test]
    fn directory_binding_retirement_keeps_the_original_effect_and_has_no_current_target() {
        let request = LocalFileDirectoryBindingRequest { operation_id: "directory.bind".into(),
            directory_ref: "a".repeat(64), expected_revision: "b".repeat(64), display_name: "Directory".into() };
        assert!(request.validate().is_ok());
        let receipt = LocalFileDirectoryBindingReceipt { effect: LocalFileEffectReceipt {
            operation_id: request.operation_id, state: LocalFileEffectState::Applied, accepted_sequence: Some(3),
            failure: None, entry: None, recycle_id: None }, catalog_state: LocalFileDirectoryCatalogState::Retired, target: None };
        let value = serde_json::to_value(&receipt).unwrap();
        assert_eq!(value["catalog_state"], "retired");
        assert_eq!(serde_json::from_value::<LocalFileDirectoryBindingReceipt>(value).unwrap(), receipt);
    }
    #[test]
    fn earlier_receipt_shape_has_no_invented_order_or_failure() {
        let earlier: LocalFileEffectReceipt = serde_json::from_value(serde_json::json!({
            "operation_id":"legacy-effect","state":"applied","entry":null,"recycle_id":null
        }))
        .expect("earlier receipt remains readable");
        assert_eq!(earlier.accepted_sequence, None);
        assert_eq!(earlier.failure, None);
    }
    #[test]
    fn rejected_ordered_receipt_retains_the_precise_failure() {
        let receipt = LocalFileEffectReceipt {
            operation_id: "ordered-effect".into(),
            state: LocalFileEffectState::Rejected,
            accepted_sequence: Some(12),
            failure: Some(LocalFileEffectFailure::NotFound),
            entry: None,
            recycle_id: None,
        };
        let encoded = serde_json::to_value(&receipt).expect("ordered receipt");
        assert_eq!(encoded["accepted_sequence"], 12);
        assert_eq!(encoded["failure"], "not_found");
        assert_eq!(
            serde_json::from_value::<LocalFileEffectReceipt>(encoded).expect("roundtrip"),
            receipt
        );
    }
    #[test]
    fn bounded_list_has_no_path_or_recursive_wire_parameter() {
        assert!(
            LocalFileListRequest {
                directory_ref: "a".repeat(64),
                cursor: None,
                page_size: 256
            }
            .validate()
            .is_ok()
        );
        assert!(
            LocalFileListRequest {
                directory_ref: "C:\\Users".into(),
                cursor: None,
                page_size: 1
            }
            .validate()
            .is_err()
        );
        assert!(
            serde_json::from_str::<LocalFileListRequest>(
                r#"{"directory_ref":"x","cursor":null,"page_size":1,"recursive":true}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<LocalFileMutation>(r#"{"kind":"restore","entry_ref":"x"}"#)
                .is_err()
        );
    }
}
