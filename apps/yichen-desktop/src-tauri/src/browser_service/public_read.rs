use std::{collections::HashSet, net::SocketAddr, time::Duration};

use dom_query::Document;
use percent_encoding::percent_decode_str;
use reqwest::{
    StatusCode,
    header::{
        ACCEPT, ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_TYPE, HeaderMap, LOCATION,
        PROXY_AUTHENTICATE, WWW_AUTHENTICATE,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime, Url, Webview};
use tokio::time::{Instant, timeout_at};
use yichen_contracts::SidecarHostRequest;

use crate::anonymous_web_transport::{self, BodyReadError};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::DesktopBeichenState;
use crate::mode::DesktopModeState;
use crate::workspace_directory::DesktopWorkspaceState;

use super::network::{BrowserNavigationGrant, destination_resolution_target};
use super::settings::{BrowserSiteDecision, BrowserSiteOperation, BrowserSitePolicySnapshot};
use super::{BrowserServiceHost, is_native_beichen_session_id};

pub(crate) const OPERATION: &str = "beichen.browser.public_read";
pub(crate) const POLICY_OPERATION: &str = "beichen.browser.public_read_policy";
pub(crate) const MEDIA_POLICY_OPERATION: &str = "beichen.browser.public_media_policy";
pub(crate) const SCOPE_DENIED: &str = "browser_service.public_read_scope_denied";
const SITE_DENIED: &str = "browser_service.public_read_site_denied";
const URL_REJECTED: &str = "browser_service.public_read_url_rejected";
const NETWORK_FAILED: &str = "browser_service.public_read_network_failed";
const CONTENT_REJECTED: &str = "browser_service.public_read_content_rejected";
const BODY_TOO_LARGE: &str = "browser_service.public_read_body_too_large";
const TIMED_OUT: &str = "browser_service.public_read_timed_out";
const CITATIONS_INVALID: &str = "beichen.conversation_citations_invalid";
const CITATIONS_UNAVAILABLE: &str = "beichen.conversation_citations_unavailable";
const CITATIONS_OPERATION: &str = "conversation.session_citations";
const MAX_URL_BYTES: usize = 2_048;
const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_EXCERPT_BYTES: usize = 8_192;
const MAX_CITATIONS: usize = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicReadRequest {
    url: String,
    #[serde(default)]
    expected_site_policy_generation: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicReadPolicyRequest {
    url: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PublicMediaPurpose {
    Discover,
    Download,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicMediaPolicyRequest {
    url: String,
    purpose: PublicMediaPurpose,
}

#[derive(Serialize)]
pub(super) struct PublicReadEvidence {
    url: String,
    source_identity_ref: String,
    body_excerpt: String,
    content_sha256: String,
}

pub(super) fn admitted_target(
    request: &SidecarHostRequest,
    parent_request_id: &str,
    native_main_renderer: bool,
) -> Result<(Url, Option<u64>), &'static str> {
    require_parent(request, parent_request_id, native_main_renderer, OPERATION)?;
    let payload = serde_json::from_value::<PublicReadRequest>(request.payload.clone())
        .map_err(|_| URL_REJECTED)?;
    Ok((normalize_url(&payload.url)?, payload.expected_site_policy_generation))
}

pub(super) fn admitted_policy_target(
    request: &SidecarHostRequest,
    parent_request_id: &str,
    native_main_renderer: bool,
) -> Result<Url, &'static str> {
    require_parent(request, parent_request_id, native_main_renderer, POLICY_OPERATION)?;
    let payload = serde_json::from_value::<PublicReadPolicyRequest>(request.payload.clone())
        .map_err(|_| URL_REJECTED)?;
    normalize_url(&payload.url)
}

pub(super) fn require_parent(
    request: &SidecarHostRequest,
    parent_request_id: &str,
    native_main_renderer: bool,
    operation: &str,
) -> Result<(), &'static str> {
    if !native_main_renderer
        || request.parent_request_id != parent_request_id
        || request.operation != operation
    {
        return Err(SCOPE_DENIED);
    }
    Ok(())
}

fn normalize_url(value: &str) -> Result<Url, &'static str> {
    if value.len() > MAX_URL_BYTES
        || !value.bytes().all(|byte| byte.is_ascii_graphic())
        || value.contains(['?', '#', '\\'])
    {
        return Err(URL_REJECTED);
    }
    let (scheme, tail) = value.split_once("://").ok_or(URL_REJECTED)?;
    let slash = tail.find('/').unwrap_or(tail.len());
    let (authority, path) = tail.split_at(slash);
    let url = Url::parse(value).map_err(|_| URL_REJECTED)?;
    let host = url.domain().ok_or(URL_REJECTED)?;
    if !scheme.eq_ignore_ascii_case("https")
        || authority.contains('@')
        || !authority
            .strip_suffix(":443")
            .unwrap_or(authority)
            .eq_ignore_ascii_case(host)
        || url.port_or_known_default() != Some(443)
        || !host.contains('.')
        || host.len() > 253
        || !host.rsplit('.').next().is_some_and(|label| {
            label
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
        })
        || [
            ".arpa",
            ".internal",
            ".invalid",
            ".lan",
            ".local",
            ".localhost",
            ".onion",
            ".test",
        ]
        .iter()
        .any(|suffix| host.ends_with(*suffix))
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || matches!(
                    label,
                    "login" | "signin" | "account" | "accounts" | "auth" | "sso" | "idp"
                )
        })
        || (!path.is_empty() && path != url.path())
        || !valid_path(url.path())
        || url.as_str().len() > MAX_URL_BYTES
    {
        return Err(URL_REJECTED);
    }
    // Reuse BrowserService's pre-DNS destination and financial policy checks.
    destination_resolution_target(url.as_str()).map_err(|_| URL_REJECTED)?;
    Ok(url)
}

fn valid_path(path: &str) -> bool {
    if path
        .as_bytes()
        .iter()
        .enumerate()
        .any(|(index, &byte)| match byte {
            b'%' => !path
                .as_bytes()
                .get(index + 1..index + 3)
                .is_some_and(|escape| escape.iter().all(u8::is_ascii_hexdigit)),
            _ => !(byte.is_ascii_alphanumeric() || b"/._~!$&'()*+,:;=@-".contains(&byte)),
        })
    {
        return false;
    }
    path.split('/').all(|raw_segment| {
        let Ok(segment) = percent_decode_str(raw_segment).decode_utf8() else {
            return false;
        };
        !matches!(segment.as_ref(), "." | "..")
            && !segment.contains(['/', '\\', '?', '#', '%'])
            && !segment.chars().any(char::is_control)
            && !segment.to_ascii_lowercase().split(';').any(|part| {
                let key = part.split('=').next().unwrap_or_default();
                let stem = key.split('.').next().unwrap_or_default();
                matches!(
                    stem,
                    "account"
                        | "accounts"
                        | "auth"
                        | "authorization"
                        | "authorize"
                        | "login"
                        | "log-in"
                        | "log_in"
                        | "logon"
                        | "log-on"
                        | "log_on"
                        | "logout"
                        | "signin"
                        | "sign-in"
                        | "sign_in"
                        | "sso"
                        | "saml"
                        | "oauth"
                        | "oauth2"
                        | "idp"
                ) || matches!(
                    key,
                    "api-key"
                        | "api_key"
                        | "apikey"
                        | "access-token"
                        | "access_token"
                        | "accesstoken"
                        | "token"
                        | "secret"
                        | "password"
                        | "signature"
                )
            })
    })
}

pub(super) fn require_current_main(app: &AppHandle) -> Result<(), &'static str> {
    require_main_renderer(&app.get_webview("main").ok_or(SCOPE_DENIED)?)
}

fn require_main_renderer<R: Runtime>(caller: &Webview<R>) -> Result<(), &'static str> {
    crate::standard_tasks::require_local_owner_webview(caller, SCOPE_DENIED)
        .map_err(|_| SCOPE_DENIED)
}

fn current_site_policies(
    app: &AppHandle,
    owner: &AuthenticatedInterconnectScope,
) -> Result<BrowserSitePolicySnapshot, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let mode = app.state::<DesktopModeState>();
    identity.check_interconnect_scope(owner)?;
    crate::ensure_personal_beichen_available(&mode)?;
    let snapshot = app
        .state::<BrowserServiceHost>()
        .site_policy_snapshot(&identity, &mode)?;
    identity.check_interconnect_scope(owner)?;
    crate::ensure_personal_beichen_available(&mode)?;
    Ok(snapshot)
}

fn site_can_read(policies: &BrowserSitePolicySnapshot, url: &str) -> bool {
    policies.decision_for_url(url, BrowserSiteOperation::Read) == BrowserSiteDecision::Allowed
}

pub(super) fn site_read_generation(
    app: &AppHandle,
    owner: &AuthenticatedInterconnectScope,
    url: &str,
) -> Result<u64, &'static str> {
    let policies = current_site_policies(app, owner)?;
    site_can_read(&policies, url)
        .then_some(policies.generation)
        .ok_or(SITE_DENIED)
}

/// A permission witness for the anonymous media transport, never a browser action.
pub(crate) fn public_media_policy(
    app: &AppHandle,
    owner: &AuthenticatedInterconnectScope,
    payload: Value,
) -> Result<Value, &'static str> {
    let request = serde_json::from_value::<PublicMediaPolicyRequest>(payload)
        .map_err(|_| URL_REJECTED)?;
    let url = normalize_url(&request.url)?;
    let policies = current_site_policies(app, owner)?;
    let generation = media_policy_generation(&policies, url.as_str(), request.purpose)?;
    Ok(json!({"site_policy_generation": generation}))
}

fn media_policy_generation(
    policies: &BrowserSitePolicySnapshot,
    url: &str,
    purpose: PublicMediaPurpose,
) -> Result<u64, &'static str> {
    // Observe-only permits finding public candidates, not downloading their bytes.
    let operation = match purpose {
        PublicMediaPurpose::Discover => BrowserSiteOperation::Read,
        PublicMediaPurpose::Download => BrowserSiteOperation::Act,
    };
    (policies.decision_for_url(url, operation) == BrowserSiteDecision::Allowed)
        .then_some(policies.generation)
        .ok_or(SITE_DENIED)
}

fn require_same_policy(before: u64, current: u64) -> Result<(), &'static str> {
    (before == current).then_some(()).ok_or(SITE_DENIED)
}

fn validated_addresses(
    url: &Url,
    addresses: Vec<SocketAddr>,
) -> Result<Vec<SocketAddr>, &'static str> {
    if addresses.len() > 64 || addresses.iter().any(|address| address.port() != 443) {
        return Err(URL_REJECTED);
    }
    let ips = addresses.iter().map(SocketAddr::ip).collect::<Vec<_>>();
    BrowserNavigationGrant::for_resolved_destination(url.as_str(), &ips)
        .map_err(|_| URL_REJECTED)?;
    Ok(addresses)
}

pub(super) async fn read(
    url: Url,
    expected_site_policy_generation: Option<u64>,
    require_current: impl Fn(&str) -> Result<u64, &'static str>,
) -> Result<PublicReadEvidence, &'static str> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let policy = require_current(url.as_str())?;
    if let Some(expected) = expected_site_policy_generation {
        require_same_policy(expected, policy)?;
    }
    let (host, port) = destination_resolution_target(url.as_str()).map_err(|_| URL_REJECTED)?;
    let resolved = timeout_at(deadline, tokio::net::lookup_host((host.as_str(), port)))
        .await
        .map_err(|_| TIMED_OUT)?
        .map_err(|_| NETWORK_FAILED)?;
    let addresses = validated_addresses(&url, resolved.collect())?;
    let client = anonymous_web_transport::pinned_client(
        &host,
        &addresses,
        Duration::from_secs(5),
        READ_TIMEOUT,
        "YiChen-Public-Reader/1.0",
    )
    .map_err(|_| NETWORK_FAILED)?;

    require_same_policy(policy, require_current(url.as_str())?)?;
    if Instant::now() >= deadline {
        return Err(TIMED_OUT);
    }
    let (media, bytes) = timeout_at(deadline, async {
        let response = client
            .get(url.clone())
            .header(ACCEPT, "text/html,application/xhtml+xml,text/plain;q=0.9")
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| NETWORK_FAILED)?;
        let media = public_body_type(response.status(), response.headers())?;
        let bytes = anonymous_web_transport::response_bytes_limited(response, MAX_BODY_BYTES)
            .await
            .map_err(|error| match error {
                BodyReadError::TooLarge => BODY_TOO_LARGE,
                BodyReadError::NetworkFailed => NETWORK_FAILED,
            })?;
        Ok::<_, &'static str>((media, bytes))
    })
    .await
    .map_err(|_| TIMED_OUT)??;

    let body_excerpt = excerpt(media, &bytes)?;
    require_same_policy(policy, require_current(url.as_str())?)?;
    if Instant::now() >= deadline {
        return Err(TIMED_OUT);
    }
    Ok(PublicReadEvidence {
        url: url.to_string(),
        source_identity_ref: source_ref(url.as_str()),
        content_sha256: digest(&body_excerpt),
        body_excerpt,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyType {
    Html,
    Plain,
}

fn public_body_type(status: StatusCode, headers: &HeaderMap) -> Result<BodyType, &'static str> {
    if status != StatusCode::OK
        || headers.contains_key(LOCATION)
        || headers.contains_key("refresh")
        || headers.contains_key(WWW_AUTHENTICATE)
        || headers.contains_key(PROXY_AUTHENTICATE)
        || headers.contains_key("cf-mitigated")
        || headers.get_all(CONTENT_DISPOSITION).iter().any(|header| {
            header
                .to_str()
                .ok()
                .and_then(|value| value.split(';').next())
                .is_none_or(|value| !value.trim().eq_ignore_ascii_case("inline"))
        })
        || headers.get_all(CONTENT_TYPE).iter().count() != 1
    {
        return Err(CONTENT_REJECTED);
    }
    let kind = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .ok_or(CONTENT_REJECTED)?;
    match kind.trim().to_ascii_lowercase().as_str() {
        "text/html" | "application/xhtml+xml" => Ok(BodyType::Html),
        "text/plain" => Ok(BodyType::Plain),
        _ => Err(CONTENT_REJECTED),
    }
}

fn excerpt(kind: BodyType, bytes: &[u8]) -> Result<String, &'static str> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| CONTENT_REJECTED)?
        .trim_start_matches('\u{feff}');
    match kind {
        BodyType::Html => html_excerpt(text),
        BodyType::Plain if !text.trim_start().starts_with('<') => bounded_excerpt(text),
        BodyType::Plain => Err(CONTENT_REJECTED),
    }
}

fn html_excerpt(text: &str) -> Result<String, &'static str> {
    let doc = Document::from(text);
    if doc
        .select(
            "meta[http-equiv='refresh' i], input[type='password' i], \
        input[autocomplete='current-password' i], input[autocomplete='one-time-code' i]",
        )
        .exists()
    {
        return Err(CONTENT_REJECTED);
    }
    // Static text only: no script, stylesheet, frames or secondary fetches.
    doc.select(
        "script,style,template,noscript,svg,canvas,iframe,object,embed,header,footer,nav,aside,\
        form,dialog,[hidden],[aria-hidden='true' i],[role='navigation' i],[role='dialog' i]",
    )
    .remove();
    for node in doc.select("[style]").nodes() {
        if node.attr("style").is_some_and(|style| {
            let css = style
                .split_ascii_whitespace()
                .collect::<String>()
                .to_ascii_lowercase();
            [
                "display:none",
                "visibility:hidden",
                "content-visibility:hidden",
            ]
            .iter()
            .any(|token| css.contains(*token))
        }) {
            node.remove_from_parent();
        }
    }
    if doc
        .select("title,h1")
        .nodes()
        .iter()
        .any(|node| access_gate(&node.text()))
    {
        return Err(CONTENT_REJECTED);
    }
    let primary = doc.select_single("main,article,[role='main' i]");
    let body = if primary.exists() {
        primary
    } else {
        doc.select_single("body")
    };
    if !body
        .select("p,pre,blockquote,li,dd,td")
        .nodes()
        .iter()
        .any(|node| node.text().chars().any(char::is_alphanumeric))
    {
        return Err(CONTENT_REJECTED);
    }
    bounded_excerpt(&body.formatted_text())
}

fn access_gate(text: &str) -> bool {
    let title = text
        .split_whitespace()
        .take(12)
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    [
        "sign in",
        "sign-in",
        "log in",
        "login",
        "authentication required",
        "access denied",
        "unauthorized",
        "verify you are human",
        "just a moment",
        "enable javascript",
        "403 forbidden",
        "404 not found",
        "page not found",
        "subscribe to continue",
        "\u{8bf7}\u{767b}\u{5f55}",
        "\u{8acb}\u{767b}\u{5165}",
        "\u{767b}\u{5f55}\u{540e}\u{67e5}\u{770b}",
    ]
    .iter()
    .any(|prefix| {
        title.strip_prefix(*prefix).is_some_and(|rest| {
            !prefix.is_ascii() || rest.chars().next().is_none_or(|ch| !ch.is_alphanumeric())
        })
    })
}

fn bounded_excerpt(text: &str) -> Result<String, &'static str> {
    let mut excerpt = String::new();
    for ch in text
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(*ch, '\n' | '\r' | '\t'))
    {
        if excerpt.len() + ch.len_utf8() > MAX_EXCERPT_BYTES {
            break;
        }
        excerpt.push(ch);
    }
    let excerpt = excerpt.trim();
    if !excerpt.chars().any(char::is_alphanumeric) || access_gate(excerpt) {
        return Err(CONTENT_REJECTED);
    }
    Ok(excerpt.to_owned())
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn source_ref(url: &str) -> String {
    format!("web-source:{}", digest(url))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationCitationsRequest {
    workspace_id: String,
    session_id: String,
    request_id: String,
    text_sha256: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationCitations {
    citations: Vec<Citation>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Citation {
    source_ref: String,
    url: String,
}

#[tauri::command]
pub(crate) async fn beichen_conversation_citations(
    app: AppHandle,
    webview: Webview,
    request: ConversationCitationsRequest,
) -> Result<ConversationCitations, &'static str> {
    require_main_renderer(&webview)?;
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let worker_app = app.clone();
    let worker_scope = scope.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        session_citations(&worker_app, &worker_scope, request)
    })
    .await
    .map_err(|_| CITATIONS_UNAVAILABLE)??;
    require_main_renderer(&webview)?;
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(&scope)?;
    crate::ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
    Ok(result)
}

fn session_citations(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: ConversationCitationsRequest,
) -> Result<ConversationCitations, &'static str> {
    let owner = &scope.native.owner_person_id;
    let workspace = &scope.native.personal_workspace_id;
    if !request.valid(workspace) {
        return Err(CITATIONS_INVALID);
    }
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    crate::ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
    app.state::<DesktopWorkspaceState>()
        .resolve_page(workspace, workspace)?;
    let beichen = app.state::<DesktopBeichenState>();
    let worker = beichen.xingshi_formal_memory_source_scope()?;
    if worker.0 != *owner {
        return Err(SCOPE_DENIED);
    }
    let value = beichen.native_conversation_session(
        owner,
        workspace,
        CITATIONS_OPERATION,
        crate::ipc::fresh_trace()?,
        json!({"session_id": request.session_id,
            "request_id": request.request_id, "text_sha256": request.text_sha256}),
    )?;
    let mut projection = checked_projection(value)?;
    if !projection.citations.is_empty() {
        let policies = current_site_policies(app, scope)?;
        projection
            .citations
            .retain(|citation| site_can_read(&policies, &citation.url));
    }
    if beichen.xingshi_formal_memory_source_scope()? != worker {
        return Err(SCOPE_DENIED);
    }
    Ok(projection)
}

impl ConversationCitationsRequest {
    fn valid(&self, workspace: &str) -> bool {
        self.workspace_id == workspace
            && is_native_beichen_session_id(&self.session_id)
            && self
                .request_id
                .strip_prefix("conversation-")
                .is_some_and(|id| lowercase_hex(id, 16))
            && lowercase_hex(&self.text_sha256, 64)
    }
}

fn lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn checked_projection(value: Value) -> Result<ConversationCitations, &'static str> {
    let projection =
        serde_json::from_value::<ConversationCitations>(value).map_err(|_| CITATIONS_INVALID)?;
    if projection.citations.len() > MAX_CITATIONS {
        return Err(CITATIONS_INVALID);
    }
    let mut seen = HashSet::new();
    for citation in &projection.citations {
        let url = normalize_url(&citation.url).map_err(|_| CITATIONS_INVALID)?;
        if citation.url != url.as_str()
            || citation.source_ref != source_ref(url.as_str())
            || !seen.insert(&citation.source_ref)
        {
            return Err(CITATIONS_INVALID);
        }
    }
    Ok(projection)
}

#[cfg(test)]
mod tests;
