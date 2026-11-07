use std::net::IpAddr;
use std::sync::OnceLock;

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use tauri::Url;

const POLICY_JSON: &str = include_str!("../../../../core/browser_security/financial_policy.json");
const DOCUMENT_GUARD: &str = include_str!("../../../../core/browser_security/financial_guard.js");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinancialPolicyError {
    PolicyUnavailable,
    InvalidDestination,
    FinancialDomain,
    FinancialRoute,
    UnclassifiedDirectIp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinancialPolicy {
    schema_version: u32,
    deny_unclassified_nonlocal_ip: bool,
    blocked_domain_suffixes: Vec<String>,
    blocked_host_labels: Vec<String>,
    blocked_route_segments: Vec<String>,
    route_query_keys: Vec<String>,
    route_file_extensions: Vec<String>,
    sources: Vec<String>,
}

fn policy() -> Result<&'static FinancialPolicy, FinancialPolicyError> {
    static POLICY: OnceLock<Result<FinancialPolicy, FinancialPolicyError>> = OnceLock::new();
    POLICY
        .get_or_init(|| {
            let policy: FinancialPolicy = serde_json::from_str(POLICY_JSON)
                .map_err(|_| FinancialPolicyError::PolicyUnavailable)?;
            if policy.schema_version != 1
                || !policy.deny_unclassified_nonlocal_ip
                || [
                    &policy.blocked_domain_suffixes,
                    &policy.blocked_host_labels,
                    &policy.blocked_route_segments,
                    &policy.route_query_keys,
                    &policy.route_file_extensions,
                    &policy.sources,
                ]
                .iter()
                .any(|values| values.is_empty() || values.iter().any(String::is_empty))
            {
                return Err(FinancialPolicyError::PolicyUnavailable);
            }
            Ok(policy)
        })
        .as_ref()
        .map_err(|error| *error)
}

pub(crate) fn require_nonfinancial_url(destination: &str) -> Result<(), FinancialPolicyError> {
    if destination.is_empty()
        || destination.len() > 8_192
        || destination.contains('\\')
        || destination.chars().any(char::is_control)
    {
        return Err(FinancialPolicyError::InvalidDestination);
    }
    let url = destination
        .parse::<Url>()
        .map_err(|_| FinancialPolicyError::InvalidDestination)?;
    require_nonfinancial_destination(&url)
}

pub(crate) fn require_nonfinancial_destination(url: &Url) -> Result<(), FinancialPolicyError> {
    let policy = policy()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default().is_none()
    {
        return Err(FinancialPolicyError::InvalidDestination);
    }
    let host = url
        .host_str()
        .ok_or(FinancialPolicyError::InvalidDestination)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if policy
        .blocked_domain_suffixes
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
    {
        return Err(FinancialPolicyError::FinancialDomain);
    }
    if host.split('.').any(|label| {
        policy
            .blocked_host_labels
            .iter()
            .any(|blocked| label == blocked)
    }) {
        return Err(FinancialPolicyError::FinancialRoute);
    }
    if host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok_and(|address| !is_local_ip(address))
    {
        return Err(FinancialPolicyError::UnclassifiedDirectIp);
    }
    if route_is_blocked(url.path(), policy)?
        || route_is_blocked(url.fragment().unwrap_or_default(), policy)?
    {
        return Err(FinancialPolicyError::FinancialRoute);
    }
    for (key, value) in url.query_pairs() {
        if policy
            .route_query_keys
            .iter()
            .any(|route_key| key.eq_ignore_ascii_case(route_key))
            && route_is_blocked(&value, policy)?
        {
            return Err(FinancialPolicyError::FinancialRoute);
        }
    }
    Ok(())
}

fn route_is_blocked(value: &str, policy: &FinancialPolicy) -> Result<bool, FinancialPolicyError> {
    let mut decoded = value.to_owned();
    for _ in 0..4 {
        let next = percent_decode_str(&decoded)
            .decode_utf8()
            .map_err(|_| FinancialPolicyError::InvalidDestination)?
            .into_owned();
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let decoded = decoded.to_lowercase();
    Ok(decoded
        .split(['/', '\\', '?', '&', ';', '=', '#', '!'])
        .any(|segment| {
            let segment = segment
                .rsplit_once('.')
                .filter(|(_, extension)| {
                    policy
                        .route_file_extensions
                        .iter()
                        .any(|value| value == extension)
                })
                .map_or(segment, |(stem, _)| stem);
            policy
                .blocked_route_segments
                .iter()
                .any(|blocked| blocked == segment)
        }))
}

fn is_local_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            address.is_loopback() || address.is_private() || address.is_link_local()
        }
        IpAddr::V6(address) => {
            address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
        }
    }
}

pub(crate) fn document_guard_script() -> String {
    let policy_json = if policy().is_ok() {
        POLICY_JSON
    } else {
        "null"
    };
    DOCUMENT_GUARD.replace("__YICHEN_FINANCIAL_POLICY__", policy_json)
}

pub(crate) const DOCUMENT_READ_GUARD: &str = r#"
if (typeof globalThis.__yichen_nonfinancial_document_v1 !== 'function'
    || !globalThis.__yichen_nonfinancial_document_v1()) {
    throw new Error('financial_destination_denied');
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Case {
        url: String,
        allowed: bool,
    }

    #[test]
    fn shared_destination_cases_match_financial_hard_gate() {
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../../../core/browser_security/financial_policy_cases.json"
        ))
        .unwrap();
        for case in cases {
            assert_eq!(
                require_nonfinancial_url(&case.url).is_ok(),
                case.allowed,
                "{}",
                case.url
            );
        }
    }

    #[test]
    fn document_guard_contains_valid_packaged_policy_and_pre_read_check() {
        assert!(policy().is_ok());
        let script = document_guard_script();
        assert!(!script.contains("__YICHEN_FINANCIAL_POLICY__"));
        assert!(script.contains("__yichen_nonfinancial_document_v1"));
        assert!(DOCUMENT_READ_GUARD.contains("throw new Error('financial_destination_denied')"));
    }
}
