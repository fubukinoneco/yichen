use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const RESOURCE_FACT_MAX_TYPE_COUNTS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceLocalFactsStatus {
    Complete,
    MissingEntries,
    Truncated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceFactCount {
    pub value: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceLocalFacts {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub primary_file_name: String,
    pub primary_extension: Option<String>,
    pub primary_media_type: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub file_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub directory_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_size_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub earliest_created_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub effective_modified_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub inspected_at_unix_ms: u64,
    pub extension_counts: Vec<ResourceFactCount>,
    pub media_type_counts: Vec<ResourceFactCount>,
    pub status: ResourceLocalFactsStatus,
}

impl ResourceFactCount {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.value.is_empty()
            || self.value.len() > 255
            || self.value.chars().any(char::is_whitespace)
            || self.count == 0
        {
            return Err(ContractValidationError::new(
                "resource_fact_count",
                "must contain one bounded non-zero fact",
            ));
        }
        Ok(())
    }
}

impl ResourceLocalFacts {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.primary_file_name.is_empty()
            || self.primary_file_name.len() > 255
            || self.primary_file_name.contains(['/', '\\'])
            || self.inspected_at_unix_ms == 0
            || self.extension_counts.len() > RESOURCE_FACT_MAX_TYPE_COUNTS
            || self.media_type_counts.len() > RESOURCE_FACT_MAX_TYPE_COUNTS
            || self
                .extension_counts
                .windows(2)
                .any(|pair| pair[0].value >= pair[1].value)
            || self
                .media_type_counts
                .windows(2)
                .any(|pair| pair[0].value >= pair[1].value)
        {
            return Err(ContractValidationError::new(
                "resource_local_facts",
                "contains invalid or unbounded deterministic facts",
            ));
        }
        if self
            .primary_extension
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 32)
            || self
                .primary_media_type
                .as_ref()
                .is_some_and(|value| value.is_empty() || value.len() > 127)
        {
            return Err(ContractValidationError::new(
                "resource_local_facts",
                "contains an invalid primary type",
            ));
        }
        for count in self.extension_counts.iter().chain(&self.media_type_counts) {
            count.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_are_metadata_only_and_allow_missing_files() {
        let facts = ResourceLocalFacts {
            resource_id: 1,
            credential_revision: 1,
            primary_file_name: "paper.pdf".to_owned(),
            primary_extension: Some("pdf".to_owned()),
            primary_media_type: Some("application/pdf".to_owned()),
            file_count: 0,
            directory_count: 0,
            total_size_bytes: 0,
            earliest_created_at_unix_ms: None,
            effective_modified_at_unix_ms: None,
            inspected_at_unix_ms: 1,
            extension_counts: Vec::new(),
            media_type_counts: Vec::new(),
            status: ResourceLocalFactsStatus::MissingEntries,
        };
        assert!(facts.validate().is_ok());
        let serialized = serde_json::to_value(facts).expect("serialize");
        assert!(serialized.get("content").is_none());
        assert!(serialized.get("hash").is_none());
        assert!(serialized.get("path").is_none());
    }
}
