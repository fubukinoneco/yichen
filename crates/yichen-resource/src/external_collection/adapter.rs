//! Unified network adapter contract for external resource collection.
//!
//! External modules never own HTTP clients, retry loops or response parsers.
//! Each resource kind declares an `ExternalConnectionPlan`; the unified
//! adapter turns an entry into one `ExternalHttpRequest`, executes it with a
//! common policy, and routes the response to a parser registered here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ExternalCollectionError, ExternalConnectionAuth, ExternalConnectionMethod,
    ExternalConnectionPlan, ExternalConnectionResponseKind, ExternalResourceEntry, invalid_input,
};

/// Unified, serializable request produced from an entry and its connection
/// plan. It never contains account secrets; authentication is expressed as an
/// opaque auth kind and injected by the executing adapter from trusted storage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body_json: Option<Value>,
    pub auth: ExternalConnectionAuth,
    pub timeout_seconds: u32,
    pub max_response_bytes: u32,
    pub max_retries: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalHttpResponse {
    pub status_code: u16,
    pub content_type: Option<String>,
    pub body: String,
}

/// Common execution boundary. A real implementation is provided by the
/// Desktop side; the resource crate only defines the contract and validates
/// requests so module code cannot bypass the unified policy.
pub trait ExternalNetworkAdapter {
    fn execute(
        &self,
        request: &ExternalHttpRequest,
    ) -> Result<ExternalHttpResponse, ExternalCollectionError>;
}

/// Builds the unified request for an entry using only its module-declared
/// connection plan. `canonical_url` is the single source of the target URL;
/// plans may later add path templates without moving network logic into
/// modules.
pub fn build_external_network_request(
    entry: &ExternalResourceEntry,
    plan: &ExternalConnectionPlan,
) -> Result<ExternalHttpRequest, ExternalCollectionError> {
    let url = entry.canonical_url.clone().ok_or_else(invalid_input)?;
    let method = match plan.method {
        ExternalConnectionMethod::Get => "GET".to_owned(),
        ExternalConnectionMethod::PostJson => "POST".to_owned(),
    };
    let headers = vec![
        (
            "User-Agent".to_owned(),
            "YichenExternalIndex/0.1".to_owned(),
        ),
        (
            "Accept".to_owned(),
            accept_header(plan.response_kind).to_owned(),
        ),
    ];
    let body_json = match plan.method {
        ExternalConnectionMethod::Get => None,
        ExternalConnectionMethod::PostJson => Some(serde_json::json!({
            "remote_id": entry.remote_id,
        })),
    };
    Ok(ExternalHttpRequest {
        method,
        url,
        headers,
        body_json,
        auth: plan.auth,
        timeout_seconds: plan.limits.timeout_seconds,
        max_response_bytes: plan.limits.max_response_bytes,
        max_retries: plan.limits.max_retries,
    })
}

fn accept_header(kind: ExternalConnectionResponseKind) -> &'static str {
    match kind {
        ExternalConnectionResponseKind::Html => "text/html,application/xhtml+xml",
        ExternalConnectionResponseKind::Json => "application/json",
        ExternalConnectionResponseKind::Text => "text/plain",
    }
}

pub(crate) fn validate_connection_plan(
    plan: &ExternalConnectionPlan,
) -> Result<(), ExternalCollectionError> {
    if plan.parser_id.is_empty()
        || plan.documentation_ref.is_empty()
        || plan.limits.timeout_seconds == 0
        || plan.limits.max_response_bytes == 0
        || plan.limits.max_retries > 16
    {
        return Err(invalid_input());
    }
    if plan.limits.max_response_bytes > 64 * 1024 * 1024 {
        return Err(invalid_input());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::external_collection::{
        ExternalCollectionErrorKind, ExternalConnectionLimits, ExternalConnectionPlan,
        ExternalEntryRole, ExternalRemoteStatus, ExternalResourceEntry, ExternalUsagePipeline,
    };

    fn entry() -> ExternalResourceEntry {
        ExternalResourceEntry {
            external_resource_id: 1,
            owner_id: "owner".to_owned(),
            module_id: "generic_web".to_owned(),
            entry_role: ExternalEntryRole::Item,
            module_resource_kind: "web_page".to_owned(),
            remote_id: "https://example.com/page".to_owned(),
            canonical_url: Some("https://example.com/page".to_owned()),
            user_display_name: "Page".to_owned(),
            usage_pipeline: Some(ExternalUsagePipeline::Web),
            account_ref: None,
            remote_status: ExternalRemoteStatus::Unknown,
            source_fields_version: 1,
            source_fields: json!({}),
            row_revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            last_successful_refresh_at_unix_ms: None,
            last_confirmed_at_unix_ms: None,
        }
    }

    fn plan(auth: ExternalConnectionAuth) -> ExternalConnectionPlan {
        ExternalConnectionPlan {
            method: ExternalConnectionMethod::Get,
            auth,
            response_kind: ExternalConnectionResponseKind::Html,
            limits: ExternalConnectionLimits {
                timeout_seconds: 20,
                max_response_bytes: 4 * 1024 * 1024,
                max_retries: 2,
            },
            parser_id: "generic_web.page.v1",
            documentation_ref: "external_collection/modules/generic_web",
        }
    }

    #[test]
    fn get_request_uses_canonical_url_without_body() {
        let request = build_external_network_request(&entry(), &plan(ExternalConnectionAuth::None))
            .expect("request should build");
        assert_eq!(request.method, "GET");
        assert_eq!(request.url, "https://example.com/page");
        assert!(request.body_json.is_none());
        assert_eq!(request.auth, ExternalConnectionAuth::None);
        assert_eq!(request.max_retries, 2);
    }

    #[test]
    fn account_auth_is_declared_but_not_embedded() {
        let request = build_external_network_request(
            &entry(),
            &plan(ExternalConnectionAuth::AccountReference),
        )
        .expect("request should build");
        assert_eq!(request.auth, ExternalConnectionAuth::AccountReference);
        assert!(
            !request
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("cookie"))
        );
    }

    #[test]
    fn post_json_request_carries_remote_id() {
        let mut target = plan(ExternalConnectionAuth::None);
        target.method = ExternalConnectionMethod::PostJson;
        let request =
            build_external_network_request(&entry(), &target).expect("request should build");
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.body_json,
            Some(json!({ "remote_id": "https://example.com/page" }))
        );
    }

    #[test]
    fn missing_canonical_url_is_invalid() {
        let mut target = entry();
        target.canonical_url = None;
        let error = build_external_network_request(&target, &plan(ExternalConnectionAuth::None))
            .expect_err("missing url should fail");
        assert_eq!(error.kind(), ExternalCollectionErrorKind::InvalidInput);
    }

    #[test]
    fn connection_plan_validation_rejects_empty_parser_and_bad_limits() {
        let mut valid = plan(ExternalConnectionAuth::None);
        assert!(validate_connection_plan(&valid).is_ok());
        valid.parser_id = "";
        assert!(validate_connection_plan(&valid).is_err());

        let mut oversized = plan(ExternalConnectionAuth::None);
        oversized.limits.max_response_bytes = 64 * 1024 * 1024 + 1;
        assert!(validate_connection_plan(&oversized).is_err());

        let mut too_many_retries = plan(ExternalConnectionAuth::None);
        too_many_retries.limits.max_retries = 17;
        assert!(validate_connection_plan(&too_many_retries).is_err());
    }
}
