use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

pub const YICHEN_CAPABILITY_REGISTRY_SCHEMA_VERSION: u16 = 1;
pub const YICHEN_CAPABILITY_REGISTRY_MAX_ENTRIES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenCapabilityKind {
    Module,
    Component,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenCapabilityAvailability {
    Available,
    Disabled,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenCapabilityWorkspaceScope {
    #[default]
    Personal,
    Server,
    PersonalAndServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenCapabilitySourceState {
    NotLoaded,
    Fresh,
    Stale,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilitySourceStatus {
    pub kind: YichenCapabilityKind,
    pub state: YichenCapabilitySourceState,
    pub status_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilityRegistryEntry {
    pub entry_id: String,
    pub kind: YichenCapabilityKind,
    pub source_id: String,
    pub display_name: String,
    pub summary: String,
    pub availability: YichenCapabilityAvailability,
    /// Runtime/workspace availability is independent from whether this entry
    /// contributes a tool provider that Beichen can call.
    #[serde(default)]
    pub workspace_scope: YichenCapabilityWorkspaceScope,
    pub exposed_to_beichen: bool,
    pub exposure_configurable: bool,
    pub provider_modules: Vec<String>,
    pub tool_package_ids: Vec<String>,
    pub operations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilityRegistrySnapshot {
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub catalog_hash: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub refreshed_at_unix_ms: Option<u64>,
    pub sources: Vec<YichenCapabilitySourceStatus>,
    pub entries: Vec<YichenCapabilityRegistryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilityRegistrySnapshotRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilityRegistryRefreshRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilityPromptPreview {
    pub content: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub estimated_tokens: u64,
    pub token_estimate_method: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub refreshed_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenCapabilityExposureUpdateRequest {
    pub entry_id: String,
    pub exposed_to_beichen: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
}

impl YichenCapabilitySourceStatus {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(status_code) = &self.status_code {
            validate_namespace("status_code", status_code)?;
        }
        if self.state == YichenCapabilitySourceState::Fresh && self.status_code.is_some() {
            return Err(ContractValidationError::new(
                "status_code",
                "must be absent for a fresh source",
            ));
        }
        Ok(())
    }
}

impl YichenCapabilityRegistryEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("entry_id", &self.entry_id)?;
        validate_identifier("source_id", &self.source_id)?;
        validate_text("display_name", &self.display_name, 128)?;
        validate_text("summary", &self.summary, 512)?;
        validate_namespaces("provider_modules", &self.provider_modules)?;
        validate_namespaces("tool_package_ids", &self.tool_package_ids)?;
        validate_identifiers("operations", &self.operations)?;
        if self.exposure_configurable == self.provider_modules.is_empty()
            || (!self.exposure_configurable && self.exposed_to_beichen)
        {
            return Err(ContractValidationError::new(
                "exposure_configurable",
                "must reflect whether a provider module can be exposed",
            ));
        }
        Ok(())
    }
}

impl YichenCapabilityRegistrySnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != YICHEN_CAPABILITY_REGISTRY_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is unsupported",
            ));
        }
        validate_lower_hex("catalog_hash", &self.catalog_hash, 64)?;
        if self.refreshed_at_unix_ms == Some(0)
            || self.entries.len() > YICHEN_CAPABILITY_REGISTRY_MAX_ENTRIES
        {
            return Err(ContractValidationError::new(
                "capability_registry",
                "contains an invalid time or entry count",
            ));
        }
        let source_kinds = self
            .sources
            .iter()
            .map(|source| source.kind)
            .collect::<Vec<_>>();
        if source_kinds
            != vec![
                YichenCapabilityKind::Module,
                YichenCapabilityKind::Component,
            ]
        {
            return Err(ContractValidationError::new(
                "sources",
                "must contain module and component sources in stable order",
            ));
        }
        for source in &self.sources {
            source.validate()?;
        }
        let refresh_state_valid = match self.refreshed_at_unix_ms {
            None => {
                self.generation == 0
                    && self.entries.is_empty()
                    && self
                        .sources
                        .iter()
                        .all(|source| source.state == YichenCapabilitySourceState::NotLoaded)
            }
            Some(_) => {
                self.generation > 0
                    && self
                        .sources
                        .iter()
                        .all(|source| source.state != YichenCapabilitySourceState::NotLoaded)
            }
        };
        if !refresh_state_valid {
            return Err(ContractValidationError::new(
                "capability_registry",
                "refresh state does not match generation and sources",
            ));
        }
        for entry in &self.entries {
            entry.validate()?;
        }
        if self.entries.windows(2).any(|pair| {
            (pair[0].kind, pair[0].entry_id.as_str()) >= (pair[1].kind, pair[1].entry_id.as_str())
        }) {
            return Err(ContractValidationError::new(
                "entries",
                "must use unique stable kind and ID order",
            ));
        }
        Ok(())
    }
}

impl YichenCapabilityExposureUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("entry_id", &self.entry_id)?;
        if self.expected_generation == 0 {
            return Err(ContractValidationError::new(
                "expected_generation",
                "must refer to a refreshed registry",
            ));
        }
        Ok(())
    }
}

fn validate_text(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.chars().count() > max_chars || value.contains('\0') {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded non-null text",
        ));
    }
    Ok(())
}

fn validate_namespaces(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    if values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(ContractValidationError::new(
            field,
            "must use unique stable order",
        ));
    }
    for value in values {
        validate_namespace(field, value)?;
    }
    Ok(())
}

fn validate_identifiers(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    if values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(ContractValidationError::new(
            field,
            "must use unique stable order",
        ));
    }
    for value in values {
        validate_identifier(field, value)?;
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            field,
            "must be fixed-length lowercase hexadecimal",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> YichenCapabilityRegistrySnapshot {
        YichenCapabilityRegistrySnapshot {
            schema_version: YICHEN_CAPABILITY_REGISTRY_SCHEMA_VERSION,
            generation: 1,
            catalog_hash: "0".repeat(64),
            refreshed_at_unix_ms: Some(10),
            sources: vec![
                YichenCapabilitySourceStatus {
                    kind: YichenCapabilityKind::Module,
                    state: YichenCapabilitySourceState::Fresh,
                    status_code: None,
                },
                YichenCapabilitySourceStatus {
                    kind: YichenCapabilityKind::Component,
                    state: YichenCapabilitySourceState::Fresh,
                    status_code: None,
                },
            ],
            entries: vec![YichenCapabilityRegistryEntry {
                entry_id: "module.resource_manager".to_owned(),
                kind: YichenCapabilityKind::Module,
                source_id: "system.resource_manager".to_owned(),
                display_name: "Resource manager".to_owned(),
                summary: "Read local indexed resources.".to_owned(),
                availability: YichenCapabilityAvailability::Available,
                workspace_scope: YichenCapabilityWorkspaceScope::Personal,
                exposed_to_beichen: true,
                exposure_configurable: true,
                provider_modules: vec!["module.resource".to_owned()],
                tool_package_ids: vec!["yichen.resource".to_owned()],
                operations: Vec::new(),
            }],
        }
    }

    #[test]
    fn validates_module_and_component_snapshot() {
        snapshot().validate().expect("valid capability registry");
        let value = serde_json::to_value(snapshot()).expect("snapshot JSON");
        assert_eq!(value["sources"].as_array().expect("sources").len(), 2);
        assert!(value["entries"][0].get("model_ids").is_none());
    }

    #[cfg(not(feature = "typescript"))]
    #[test]
    fn public_registry_contract_rejects_retired_channel_fields() {
        let mut value = serde_json::to_value(snapshot()).expect("snapshot JSON");
        value["entries"][0]["model_ids"] = serde_json::json!([]);
        assert!(serde_json::from_value::<YichenCapabilityRegistrySnapshot>(value).is_err());
        assert!(serde_json::from_str::<YichenCapabilityKind>("\"channel\"").is_err());
    }

    #[test]
    fn non_callable_entries_cannot_claim_exposure() {
        let mut value = snapshot();
        value.entries[0].provider_modules.clear();
        assert!(value.validate().is_err());
    }
}
