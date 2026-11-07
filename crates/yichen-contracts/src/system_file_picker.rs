use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, FileReadRequest, validation::validate_namespace};

pub const SYSTEM_FILE_PICKER_MAX_ITEMS: usize = 64;
pub const SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS: usize = 1_000;
pub const SYSTEM_FILE_PICKER_MAX_ENUMERATION_DEPTH: u8 = 12;
pub const SYSTEM_SAVE_FILE_MAX_BYTES: usize = 33_554_432;
pub const RESOURCE_DATA_DIRECTORY: &str = "resource-data";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SystemFilePickerMode {
    Files,
    Directories,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SystemFilePickerItemKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerComponentScope {
    pub component_id: String,
    pub instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerRequest {
    pub request_id: String,
    pub mode: SystemFilePickerMode,
    pub multiple: bool,
    pub recursive: bool,
    pub title: Option<String>,
    pub filters: Vec<SystemFilePickerFilter>,
    pub purpose: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerRegisterRequest {
    pub component_scope: Option<SystemFilePickerComponentScope>,
    pub request: SystemFilePickerRequest,
    pub selected_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerItem {
    pub item_ref: String,
    pub display_name: String,
    pub kind: SystemFilePickerItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerEnumerateRequest {
    pub component_scope: Option<SystemFilePickerComponentScope>,
    pub directory_ref: String,
    pub recursive: bool,
    pub extensions: Vec<String>,
    pub max_items: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerReadRequest {
    pub component_scope: Option<SystemFilePickerComponentScope>,
    pub read: FileReadRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerReleaseRequest {
    pub component_scope: Option<SystemFilePickerComponentScope>,
    pub item_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerReleaseResult {
    pub released_item_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerRenewRequest {
    pub component_scope: Option<SystemFilePickerComponentScope>,
    pub item_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerRenewResult {
    pub renewed_item_refs: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerEnumeratedItem {
    pub item_ref: String,
    pub display_name: String,
    pub kind: SystemFilePickerItemKind,
    pub relative_display_path: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerEnumerateResult {
    pub directory_ref: String,
    pub items: Vec<SystemFilePickerEnumeratedItem>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SystemFilePickerSelectionStatus {
    Selected,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemSaveFileRequest {
    pub suggested_name: String,
    pub format: String,
    pub mime_type: String,
    #[cfg_attr(feature = "typescript", ts(type = "number[]"))]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemSaveFileCommandRequest {
    pub component_scope: Option<SystemFilePickerComponentScope>,
    pub file: SystemSaveFileRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SystemSaveFileStatus {
    Saved,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SystemSaveFileFailure {
    TargetInvalid,
    WriteFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemSaveFileResult {
    pub status: SystemSaveFileStatus,
    pub display_name: Option<String>,
    pub size_bytes: Option<u32>,
    pub failure: Option<SystemSaveFileFailure>,
    pub message_key: String,
}

/// A resource save returns a relative display location, never path authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemResourceSaveResult {
    pub file: SystemSaveFileResult,
    pub relative_path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemFilePickerSelection {
    pub request_id: String,
    pub status: SystemFilePickerSelectionStatus,
    pub selection_id: Option<String>,
    pub items: Vec<SystemFilePickerItem>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
}

impl SystemFilePickerFilter {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_text("filter.name", &self.name, 64)?;
        if self.extensions.is_empty() || self.extensions.len() > 32 {
            return Err(ContractValidationError::new(
                "filter.extensions",
                "must contain between 1 and 32 extensions",
            ));
        }
        if self.extensions.windows(2).any(|pair| pair[0] >= pair[1])
            || self.extensions.iter().any(|extension| {
                extension.is_empty()
                    || extension.len() > 24
                    || !extension.is_ascii()
                    || extension.starts_with('.')
                    || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
        {
            return Err(ContractValidationError::new(
                "filter.extensions",
                "must be sorted unique alphanumeric extensions without dots",
            ));
        }
        Ok(())
    }
}

impl SystemFilePickerRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)?;
        validate_namespace("purpose", &self.purpose)?;
        if let Some(title) = &self.title {
            validate_text("title", title, 128)?;
        }
        if self.filters.len() > 16 {
            return Err(ContractValidationError::new(
                "filters",
                "contains too many filters",
            ));
        }
        for filter in &self.filters {
            filter.validate()?;
        }
        if self.mode == SystemFilePickerMode::Directories && !self.filters.is_empty() {
            return Err(ContractValidationError::new(
                "filters",
                "directory selection cannot use extension filters",
            ));
        }
        if self.mode == SystemFilePickerMode::Files && self.recursive {
            return Err(ContractValidationError::new(
                "recursive",
                "is only valid for directory selection",
            ));
        }
        Ok(())
    }
}

impl SystemFilePickerRegisterRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(scope) = &self.component_scope {
            scope.validate()?;
        }
        self.request.validate()?;
        if self.selected_paths.is_empty()
            || self.selected_paths.len() > SYSTEM_FILE_PICKER_MAX_ITEMS
            || (!self.request.multiple && self.selected_paths.len() != 1)
        {
            return Err(ContractValidationError::new(
                "selected_paths",
                "does not match the picker multiplicity or item limit",
            ));
        }
        if self
            .selected_paths
            .iter()
            .any(|path| path.trim().is_empty() || path.len() > 32_768 || path.contains('\0'))
        {
            return Err(ContractValidationError::new(
                "selected_paths",
                "contains an invalid platform path",
            ));
        }
        Ok(())
    }
}

impl SystemFilePickerSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)?;
        match self.status {
            SystemFilePickerSelectionStatus::Cancelled
                if self.selection_id.is_none()
                    && self.items.is_empty()
                    && self.expires_at_unix_ms.is_none() => {}
            SystemFilePickerSelectionStatus::Selected
                if self.selection_id.is_some()
                    && !self.items.is_empty()
                    && self.items.len() <= SYSTEM_FILE_PICKER_MAX_ITEMS
                    && self.expires_at_unix_ms.is_some() =>
            {
                validate_identifier(
                    "selection_id",
                    self.selection_id.as_deref().expect("guarded selection id"),
                )?;
                let mut unique = BTreeSet::new();
                for item in &self.items {
                    validate_identifier("item_ref", &item.item_ref)?;
                    validate_text("display_name", &item.display_name, 255)?;
                    if (item.kind == SystemFilePickerItemKind::File) != item.size_bytes.is_some() {
                        return Err(ContractValidationError::new(
                            "item.size_bytes",
                            "must be present only for selected files",
                        ));
                    }
                    if !unique.insert(item.item_ref.as_str()) {
                        return Err(ContractValidationError::new(
                            "items",
                            "must contain unique item references",
                        ));
                    }
                }
            }
            _ => {
                return Err(ContractValidationError::new(
                    "selection",
                    "contains fields inconsistent with status",
                ));
            }
        }
        Ok(())
    }
}

impl SystemFilePickerEnumerateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(scope) = &self.component_scope {
            scope.validate()?;
        }
        validate_identifier("directory_ref", &self.directory_ref)?;
        if self.max_items == 0
            || usize::from(self.max_items) > SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS
        {
            return Err(ContractValidationError::new(
                "max_items",
                "must be within the bounded directory enumeration limit",
            ));
        }
        if self.extensions.is_empty()
            || self.extensions.len() > 32
            || self.extensions.windows(2).any(|pair| pair[0] >= pair[1])
            || self.extensions.iter().any(|extension| {
                extension.is_empty()
                    || extension.len() > 24
                    || !extension.is_ascii()
                    || !extension
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        {
            return Err(ContractValidationError::new(
                "extensions",
                "must contain sorted unique lowercase alphanumeric extensions",
            ));
        }
        Ok(())
    }
}

impl SystemFilePickerComponentScope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("component_id", &self.component_id)?;
        validate_identifier("instance_id", &self.instance_id)
    }
}

impl SystemFilePickerReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(scope) = &self.component_scope {
            scope.validate()?;
        }
        self.read.validate()
    }
}

impl SystemFilePickerReleaseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(scope) = &self.component_scope {
            scope.validate()?;
        }
        validate_item_refs("item_refs", &self.item_refs)
    }
}

impl SystemFilePickerReleaseResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.released_item_refs.len() > SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS {
            return Err(ContractValidationError::new(
                "released_item_refs",
                "exceeds the bounded batch release limit",
            ));
        }
        validate_optional_item_refs("released_item_refs", &self.released_item_refs)
    }
}

impl SystemFilePickerRenewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(scope) = &self.component_scope {
            scope.validate()?;
        }
        validate_item_refs("item_refs", &self.item_refs)
    }
}

impl SystemFilePickerRenewResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expires_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must identify a future lease boundary",
            ));
        }
        validate_item_refs("renewed_item_refs", &self.renewed_item_refs)
    }
}

impl SystemFilePickerEnumerateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("directory_ref", &self.directory_ref)?;
        if self.items.len() > SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS {
            return Err(ContractValidationError::new(
                "items",
                "exceeds the bounded directory enumeration limit",
            ));
        }
        let mut unique = BTreeSet::new();
        for item in &self.items {
            validate_identifier("item_ref", &item.item_ref)?;
            validate_text("display_name", &item.display_name, 255)?;
            validate_text("relative_display_path", &item.relative_display_path, 1_024)?;
            if item.kind != SystemFilePickerItemKind::File
                || !unique.insert(item.item_ref.as_str())
                || item.relative_display_path.starts_with('/')
                || item.relative_display_path.contains('\\')
                || item
                    .relative_display_path
                    .split('/')
                    .any(|component| component.is_empty() || component == "." || component == "..")
            {
                return Err(ContractValidationError::new(
                    "items",
                    "must contain unique file references and safe relative display paths",
                ));
            }
        }
        Ok(())
    }
}

impl SystemSaveFileRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_suggested_file_name(&self.suggested_name)?;
        validate_file_format(&self.format)?;
        validate_mime_type(&self.mime_type)?;
        if self.bytes.len() > SYSTEM_SAVE_FILE_MAX_BYTES {
            return Err(ContractValidationError::new(
                "bytes",
                "exceeds the bounded Save As payload size",
            ));
        }
        if let Some(extension) = self.suggested_name.rsplit_once('.').map(|(_, value)| value) {
            if !extension.eq_ignore_ascii_case(&self.format) {
                return Err(ContractValidationError::new(
                    "suggested_name",
                    "extension must match format when one is provided",
                ));
            }
        }
        Ok(())
    }
}

impl SystemSaveFileCommandRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(scope) = &self.component_scope {
            scope.validate()?;
        }
        self.file.validate()
    }
}

fn validate_item_refs(
    field: &'static str,
    item_refs: &[String],
) -> Result<(), ContractValidationError> {
    if item_refs.is_empty() || item_refs.len() > SYSTEM_FILE_PICKER_MAX_ENUMERATED_ITEMS {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded non-empty reference batch",
        ));
    }
    validate_optional_item_refs(field, item_refs)
}

fn validate_optional_item_refs(
    field: &'static str,
    item_refs: &[String],
) -> Result<(), ContractValidationError> {
    let mut unique = BTreeSet::new();
    for item_ref in item_refs {
        validate_identifier("item_ref", item_ref)?;
        if !unique.insert(item_ref) {
            return Err(ContractValidationError::new(
                field,
                "must contain unique item references",
            ));
        }
    }
    Ok(())
}

impl SystemSaveFileResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("message_key", &self.message_key)?;
        match self.status {
            SystemSaveFileStatus::Saved
                if self.display_name.is_some()
                    && self.size_bytes.is_some()
                    && self.failure.is_none() =>
            {
                validate_suggested_file_name(
                    self.display_name.as_deref().expect("guarded display name"),
                )?;
            }
            SystemSaveFileStatus::Cancelled
                if self.display_name.is_none()
                    && self.size_bytes.is_none()
                    && self.failure.is_none() => {}
            SystemSaveFileStatus::Failed
                if self.display_name.is_none()
                    && self.size_bytes.is_none()
                    && self.failure.is_some() => {}
            _ => {
                return Err(ContractValidationError::new(
                    "save_file_result",
                    "contains fields inconsistent with status",
                ));
            }
        }
        Ok(())
    }
}

fn validate_suggested_file_name(value: &str) -> Result<(), ContractValidationError> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 256
        || value == "."
        || value == ".."
        || value.ends_with('.')
        || value.ends_with(' ')
        || value
            .chars()
            .any(|character| character.is_control() || "<>:\"/\\|?*".contains(character))
    {
        return Err(ContractValidationError::new(
            "suggested_name",
            "must be a bounded platform-safe base file name",
        ));
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or(value)
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(ContractValidationError::new(
            "suggested_name",
            "must not use a reserved platform file name",
        ));
    }
    Ok(())
}

fn validate_file_format(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 24
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    {
        return Err(ContractValidationError::new(
            "format",
            "must be a lowercase alphanumeric extension without a dot",
        ));
    }
    Ok(())
}

fn validate_mime_type(value: &str) -> Result<(), ContractValidationError> {
    let mut segments = value.split('/');
    let first = segments.next().unwrap_or_default();
    let second = segments.next().unwrap_or_default();
    if value.len() > 128
        || first.is_empty()
        || second.is_empty()
        || segments.next().is_some()
        || !value.is_ascii()
        || value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(ContractValidationError::new(
            "mime_type",
            "must be one bounded ASCII media type",
        ));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > maximum || value.contains('\0') {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded non-blank text",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_and_file_requests_have_distinct_options() {
        let directory = SystemFilePickerRequest {
            request_id: "picker-01".to_owned(),
            mode: SystemFilePickerMode::Directories,
            multiple: true,
            recursive: true,
            title: Some("选择资源目录".to_owned()),
            filters: Vec::new(),
            purpose: "resource.import".to_owned(),
        };
        assert!(directory.validate().is_ok());
        let mut invalid = directory;
        invalid.filters = vec![SystemFilePickerFilter {
            name: "Text".to_owned(),
            extensions: vec!["txt".to_owned()],
        }];
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn public_selection_contains_no_absolute_path_field() {
        let selected = SystemFilePickerSelection {
            request_id: "picker-01".to_owned(),
            status: SystemFilePickerSelectionStatus::Selected,
            selection_id: Some("selection-01".to_owned()),
            items: vec![SystemFilePickerItem {
                item_ref: "item-01".to_owned(),
                display_name: "notes.txt".to_owned(),
                kind: SystemFilePickerItemKind::File,
                size_bytes: Some(42),
            }],
            expires_at_unix_ms: Some(1_750_000_600_000),
        };
        assert!(selected.validate().is_ok());
        let value = serde_json::to_value(&selected).expect("serialize");
        assert!(value.get("path").is_none());
        assert!(value["items"][0].get("path").is_none());
        let mut missing_size = selected;
        missing_size.items[0].size_bytes = None;
        assert!(missing_size.validate().is_err());
    }

    #[test]
    fn public_selection_preserves_picker_order_and_rejects_duplicates() {
        let item = |item_ref: &str| SystemFilePickerItem {
            item_ref: item_ref.to_owned(),
            display_name: format!("{item_ref}.txt"),
            kind: SystemFilePickerItemKind::File,
            size_bytes: Some(42),
        };
        let selected = SystemFilePickerSelection {
            request_id: "picker-order".to_owned(),
            status: SystemFilePickerSelectionStatus::Selected,
            selection_id: Some("selection-order".to_owned()),
            items: vec![item("item-z"), item("item-a")],
            expires_at_unix_ms: Some(1_750_000_600_000),
        };
        assert!(selected.validate().is_ok());
        let duplicate = SystemFilePickerSelection {
            items: vec![item("item-a"), item("item-a")],
            ..selected
        };
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn save_file_request_is_bounded_and_rejects_path_material() {
        let request = SystemSaveFileRequest {
            suggested_name: "journal.html".to_owned(),
            format: "html".to_owned(),
            mime_type: "text/html".to_owned(),
            bytes: b"<p>hello</p>".to_vec(),
        };
        assert!(request.validate().is_ok());

        let path_like = SystemSaveFileRequest {
            suggested_name: "C:\\private\\journal.html".to_owned(),
            ..request.clone()
        };
        assert!(path_like.validate().is_err());
        let too_large = SystemSaveFileRequest {
            bytes: vec![0; SYSTEM_SAVE_FILE_MAX_BYTES + 1],
            ..request
        };
        assert!(too_large.validate().is_err());
    }

    #[test]
    fn save_file_result_has_no_local_path_surface() {
        let result = SystemSaveFileResult {
            status: SystemSaveFileStatus::Saved,
            display_name: Some("journal.html".to_owned()),
            size_bytes: Some(12),
            failure: None,
            message_key: "system_file_picker.save_file.saved".to_owned(),
        };
        assert!(result.validate().is_ok());
        let value = serde_json::to_value(result).expect("serialize result");
        assert!(value.get("path").is_none());
        assert!(!value.to_string().contains("C:\\\\"));
    }

    #[test]
    fn save_file_status_fields_are_consistent() {
        let invalid = SystemSaveFileResult {
            status: SystemSaveFileStatus::Cancelled,
            display_name: Some("journal.txt".to_owned()),
            size_bytes: None,
            failure: None,
            message_key: "system_file_picker.save_file.cancelled".to_owned(),
        };
        assert!(invalid.validate().is_err());
    }
}
