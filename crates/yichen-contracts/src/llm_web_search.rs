use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const LLM_WEB_SEARCH_OPERATION: &str = "llm.web_search";
pub const LLM_WEB_SEARCH_MAX_QUERY_CHARS: usize = 512;
pub const LLM_WEB_SEARCH_MAX_RESULTS: usize = 20;
pub const LLM_WEB_SEARCH_MAX_TITLE_CHARS: usize = 512;
pub const LLM_WEB_SEARCH_MAX_SNIPPET_CHARS: usize = 4_096;
pub const LLM_WEB_SEARCH_MAX_URL_CHARS: usize = 2_048;
pub const LLM_WEB_SEARCH_MAX_RESULT_BYTES: usize = 131_072;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWebSearchBackend {
    #[serde(alias = "duckduckgo_lightweight")]
    LocalNoApi,
    DeepseekApi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWebSearchProvider {
    So360Html,
    DeepseekApi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWebSearchSafeSearch {
    Off,
    Moderate,
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWebSearchTimeRange {
    Day,
    Week,
    Month,
    Year,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWebSearchRequest {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safesearch: Option<LlmWebSearchSafeSearch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_range: Option<LlmWebSearchTimeRange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWebSearchEntry {
    pub rank: u32,
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWebSearchResult {
    pub schema_version: String,
    pub backend: LlmWebSearchBackend,
    pub provider: LlmWebSearchProvider,
    pub query: String,
    pub results: Vec<LlmWebSearchEntry>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub retrieved_at_unix_ms: u64,
    pub truncated: bool,
}

impl LlmWebSearchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_query(&self.query)?;
        if self
            .limit
            .is_some_and(|limit| limit == 0 || limit as usize > LLM_WEB_SEARCH_MAX_RESULTS)
        {
            return Err(ContractValidationError::new(
                "limit",
                "must be between 1 and the search result limit",
            ));
        }
        if let Some(region) = &self.region
            && (region.is_empty()
                || region.len() > 17
                || !region
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
        {
            return Err(ContractValidationError::new(
                "region",
                "must be a bounded locale identifier",
            ));
        }
        Ok(())
    }
}

impl LlmWebSearchResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != "1.0" {
            return Err(ContractValidationError::new(
                "schema_version",
                "must be the supported search result version",
            ));
        }
        validate_query(&self.query)?;
        if !matches!(
            (self.backend, self.provider),
            (
                LlmWebSearchBackend::LocalNoApi,
                LlmWebSearchProvider::So360Html
            ) | (
                LlmWebSearchBackend::DeepseekApi,
                LlmWebSearchProvider::DeepseekApi
            )
        ) {
            return Err(ContractValidationError::new(
                "provider",
                "must identify a provider compatible with the selected search backend",
            ));
        }
        if self.retrieved_at_unix_ms == 0 || self.results.len() > LLM_WEB_SEARCH_MAX_RESULTS {
            return Err(ContractValidationError::new(
                "llm_web_search_result",
                "contains an invalid observation time or result count",
            ));
        }
        let mut urls = BTreeSet::new();
        for (index, result) in self.results.iter().enumerate() {
            result.validate(index as u32 + 1)?;
            if !urls.insert(result.url.as_str()) {
                return Err(ContractValidationError::new(
                    "url",
                    "search result URLs must be unique",
                ));
            }
        }
        let bytes = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("llm_web_search_result", "must serialize"))?;
        if bytes.len() > LLM_WEB_SEARCH_MAX_RESULT_BYTES {
            return Err(ContractValidationError::new(
                "llm_web_search_result",
                "exceeds the search result byte limit",
            ));
        }
        Ok(())
    }
}

impl LlmWebSearchEntry {
    fn validate(&self, expected_rank: u32) -> Result<(), ContractValidationError> {
        if self.rank != expected_rank {
            return Err(ContractValidationError::new(
                "rank",
                "search result ranks must be consecutive",
            ));
        }
        validate_bounded_text("title", &self.title, 1, LLM_WEB_SEARCH_MAX_TITLE_CHARS)?;
        validate_bounded_text(
            "snippet",
            &self.snippet,
            0,
            LLM_WEB_SEARCH_MAX_SNIPPET_CHARS,
        )?;
        validate_public_result_url(&self.url)?;
        if let Some(published_at) = &self.published_at {
            validate_bounded_text("published_at", published_at, 1, 128)?;
        }
        Ok(())
    }
}

fn validate_query(value: &str) -> Result<(), ContractValidationError> {
    validate_bounded_text("query", value, 1, LLM_WEB_SEARCH_MAX_QUERY_CHARS)
}

fn validate_bounded_text(
    field: &'static str,
    value: &str,
    minimum_chars: usize,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if value.trim() != value
        || chars < minimum_chars
        || chars > maximum_chars
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return Err(ContractValidationError::new(
            field,
            "contains invalid or out-of-range text",
        ));
    }
    Ok(())
}

fn validate_public_result_url(value: &str) -> Result<(), ContractValidationError> {
    if value.trim() != value
        || value.chars().count() > LLM_WEB_SEARCH_MAX_URL_CHARS
        || value.chars().any(char::is_whitespace)
    {
        return Err(ContractValidationError::new(
            "url",
            "contains invalid or out-of-range text",
        ));
    }
    let remainder = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .ok_or_else(|| {
            ContractValidationError::new("url", "must use an HTTP(S) public result URL")
        })?;
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.starts_with(':') {
        return Err(ContractValidationError::new(
            "url",
            "must not contain credentials or an empty host",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_result() -> LlmWebSearchResult {
        LlmWebSearchResult {
            schema_version: "1.0".to_owned(),
            backend: LlmWebSearchBackend::LocalNoApi,
            provider: LlmWebSearchProvider::So360Html,
            query: "CPU-Z official version".to_owned(),
            results: vec![LlmWebSearchEntry {
                rank: 1,
                title: "CPU-Z".to_owned(),
                url: "https://www.cpuid.com/softwares/cpu-z.html".to_owned(),
                snippet: "Official CPU-Z product page.".to_owned(),
                published_at: None,
            }],
            retrieved_at_unix_ms: 1,
            truncated: false,
        }
    }

    #[test]
    fn search_contract_accepts_a_bounded_normalized_result() {
        let request = LlmWebSearchRequest {
            query: "CPU-Z official version".to_owned(),
            limit: Some(8),
            region: Some("cn-zh".to_owned()),
            safesearch: Some(LlmWebSearchSafeSearch::Moderate),
            time_range: None,
        };
        assert!(request.validate().is_ok());
        assert!(valid_result().validate().is_ok());
        let mut deepseek_result = valid_result();
        deepseek_result.backend = LlmWebSearchBackend::DeepseekApi;
        deepseek_result.provider = LlmWebSearchProvider::DeepseekApi;
        assert!(deepseek_result.validate().is_ok());
        assert_eq!(
            serde_json::to_value(deepseek_result.provider).expect("serialize provider"),
            "deepseek_api"
        );

        let wire = serde_json::to_value(request).expect("serialize request");
        assert!(wire.get("backend").is_none());
        assert!(wire.get("provider").is_none());
        assert!(wire.get("api_key").is_none());
    }

    #[test]
    fn search_contract_rejects_credentials_duplicates_and_rank_gaps() {
        let mut result = valid_result();
        result.results[0].url = "https://secret@example.com/private".to_owned();
        assert!(result.validate().is_err());

        let mut result = valid_result();
        result.results.push(result.results[0].clone());
        result.results[1].rank = 2;
        assert!(result.validate().is_err());

        let mut result = valid_result();
        result.results[0].rank = 2;
        assert!(result.validate().is_err());

        let mut result = valid_result();
        result.provider = LlmWebSearchProvider::DeepseekApi;
        assert!(result.validate().is_err());
    }

    #[test]
    fn search_contract_rejects_retired_providers_and_backend_overrides() {
        for provider in ["brave_api", "baidu_html", "bing_rss", "duckduckgo_html"] {
            assert!(serde_json::from_value::<LlmWebSearchProvider>(
                serde_json::json!(provider)
            ).is_err());
        }
        assert!(serde_json::from_value::<LlmWebSearchBackend>(
            serde_json::json!("brave_api")
        ).is_err());
        let mut result = valid_result();
        result.backend = LlmWebSearchBackend::DeepseekApi;
        assert!(result.validate().is_err());
    }
}
