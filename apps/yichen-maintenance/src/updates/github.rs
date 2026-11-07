use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use reqwest::blocking::Client;
use yichen_identity::{ProtectedSecretRef, ProtectedSecretStore, SecretBytes};
use yichen_platform_credentials::SystemProtectedSecretStore;
use crate::{MaintenanceResult, managed::{ManagedContext, Lease, now_ms, download}, tree};
use super::{UpdateConfig, package::{self, PreparedUpdate}};

const API_VERSION: &str = "2026-03-10";

// Never derive Debug or return this type through a public command response.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tokens { access_token: String, refresh_token: String, expires_at_ms: u64, refresh_expires_at_ms: u64 }

fn token_response(value: Value) -> MaintenanceResult<Tokens> {
    let access = value["access_token"].as_str().ok_or("maintenance.github.authorization_failed")?;
    let refresh = value["refresh_token"].as_str().ok_or("maintenance.github.expiring_token_required")?;
    let seconds = value["expires_in"].as_u64().filter(|n| *n > 0 && *n <= 28800).ok_or("maintenance.github.expiring_token_required")?;
    let refresh_seconds = value["refresh_token_expires_in"].as_u64().filter(|n| *n > 0 && *n <= 15897600)
        .ok_or("maintenance.github.expiring_token_required")?;
    if !access.starts_with("ghu_") || !refresh.starts_with("ghr_") || access.len() > 512 || refresh.len() > 512
        || value["token_type"] != "bearer" || value["scope"] != "" {
        return Err("maintenance.github.app_token_required".into());
    }
    let now = now_ms();
    Ok(Tokens { access_token: access.into(), refresh_token: refresh.into(), expires_at_ms: now + seconds * 1000,
        refresh_expires_at_ms: now + refresh_seconds * 1000 })
}

fn reference(context: &ManagedContext, config: &UpdateConfig) -> MaintenanceResult<ProtectedSecretRef> {
    use sha2::{Digest, Sha256};
    let client = config.client_id.as_deref().ok_or("maintenance.update.release_not_configured")?;
    let client_digest = format!("{:x}", Sha256::digest(client.as_bytes()));
    ProtectedSecretRef::new(format!("yichen.update.{}.{}", &crate::installation_digest(&context.installation_root)[..16], &client_digest[..16]))
        .map_err(|_| "maintenance.github.credential_reference_invalid".into())
}

fn store_tokens(context: &ManagedContext, config: &UpdateConfig, tokens: &Tokens) -> MaintenanceResult<()> {
    let bytes = serde_json::to_vec(tokens).map_err(|_| "maintenance.github.credential_save_failed")?;
    let secret = SecretBytes::from_bytes(bytes).map_err(|_| "maintenance.github.credential_save_failed")?;
    let store = SystemProtectedSecretStore::new();
    let reference = reference(context, config)?;
    store.store_replace(&reference, &secret).map_err(|_| "maintenance.github.credential_save_failed_reauthorize")?;
    let saved = store.load(&reference).map_err(|_| "maintenance.github.credential_save_failed_reauthorize")?;
    if saved.expose() != secret.expose() { return Err("maintenance.github.credential_save_failed_reauthorize".into()); }
    Ok(())
}

fn post(client: &Client, endpoint: &str, parameters: &[(&str, &str)]) -> MaintenanceResult<Value> {
    let response = client.post(format!("https://github.com/login/{endpoint}")).header("Accept", "application/json")
        .form(parameters).timeout(Duration::from_secs(30)).send().map_err(|_| "maintenance.github.authorization_network_failed")?;
    let body = download::bounded_body(download::success(response)?, 16 * 1024)?;
    serde_json::from_slice(&body).map_err(|_| "maintenance.github.authorization_response_invalid".into())
}

fn api(client: &Client, token: &str, path: &str) -> MaintenanceResult<Value> {
    let response = client.get(format!("https://api.github.com{path}")).bearer_auth(token)
        .header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", API_VERSION)
        .timeout(Duration::from_secs(30)).send().map_err(|_| "maintenance.github.api_network_failed")?;
    let bytes = download::bounded_body(download::success(response)?, 2 * 1024 * 1024)?;
    serde_json::from_slice(&bytes).map_err(|_| "maintenance.github.api_response_invalid".into())
}

fn installation_id(config: &UpdateConfig, installations: &Value) -> MaintenanceResult<u64> {
    let entries = installations["installations"].as_array().ok_or("maintenance.github.installation_scope_invalid")?;
    if installations["total_count"] != 1 || entries.len() != 1 {
        return Err("maintenance.github.single_release_repository_required".into());
    }
    let entry = &entries[0];
    let permissions = entry["permissions"].as_object().ok_or("maintenance.github.permissions_invalid")?;
    if entry["app_id"].as_u64() != config.app_id || entry["repository_selection"] != "selected"
        || permissions.len() != 2 || permissions.get("contents").and_then(Value::as_str) != Some("read")
        || permissions.get("metadata").and_then(Value::as_str) != Some("read") || !entry["suspended_at"].is_null() {
        return Err("maintenance.github.read_only_app_required".into());
    }
    entry["id"].as_u64().filter(|id| *id != 0).ok_or("maintenance.github.installation_scope_invalid".into())
}

fn validate_repositories(config: &UpdateConfig, repositories: &Value) -> MaintenanceResult<()> {
    let repos = repositories["repositories"].as_array().ok_or("maintenance.github.repository_scope_invalid")?;
    if repositories["total_count"] != 1 || repos.len() != 1 || repos[0]["id"].as_u64() != config.repository_id
        || repos[0]["full_name"].as_str() != Some(&config.repository) || repos[0]["private"] != true {
        return Err("maintenance.github.single_release_repository_required".into());
    }
    Ok(())
}

fn verify_scope(client: &Client, config: &UpdateConfig, token: &str) -> MaintenanceResult<()> {
    let installation = installation_id(config, &api(client, token, "/user/installations?per_page=100")?)?;
    validate_repositories(config, &api(client, token, &format!("/user/installations/{installation}/repositories?per_page=100"))?)
}

fn poll_action(error: &str, interval: &mut u64, advertised: Option<u64>) -> MaintenanceResult<()> {
    match error {
        "authorization_pending" => Ok(()),
        "slow_down" => { *interval = interval.saturating_add(5).max(advertised.unwrap_or(0)); Ok(()) },
        "access_denied" => Err("maintenance.github.authorization_cancelled".into()),
        "expired_token" | "token_expired" => Err("maintenance.github.authorization_expired".into()),
        _ => Err("maintenance.github.authorization_failed".into()),
    }
}

pub fn authorize(context: &ManagedContext) -> MaintenanceResult<()> {
    let config = UpdateConfig::read(context)?;
    config.require_configured()?;
    let _lease = Lease::acquire(context, "github-auth.lock")?;
    let client = download::client()?;
    let client_id = config.client_id.as_deref().ok_or("maintenance.update.release_not_configured")?;
    let device = post(&client, "device/code", &[("client_id", client_id), ("scope", "offline_access")])?;
    let code = device["device_code"].as_str().filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("maintenance.github.device_response_invalid")?;
    let user_code = device["user_code"].as_str().filter(|s| s.len() == 9 && s.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'-'))
        .ok_or("maintenance.github.device_response_invalid")?;
    if device["verification_uri"] != "https://github.com/login/device" { return Err("maintenance.github.device_response_invalid".into()); }
    let expiry = device["expires_in"].as_u64().filter(|n| *n > 0 && *n <= 1800).ok_or("maintenance.github.device_response_invalid")?;
    let mut interval = device["interval"].as_u64().filter(|n| *n > 0 && *n <= 60).ok_or("maintenance.github.device_response_invalid")?;
    println!("Open https://github.com/login/device and enter {user_code}. Ctrl+C cancels. Only the private release repository is requested.");
    let deadline = Instant::now() + Duration::from_secs(expiry);
    loop {
        let delay = Duration::from_secs(interval);
        if Instant::now() + delay >= deadline { return Err("maintenance.github.authorization_expired".into()); }
        std::thread::sleep(delay);
        let repo_id = config.repository_id.ok_or("maintenance.update.release_not_configured")?.to_string();
        let result = post(&client, "oauth/access_token", &[("client_id", client_id), ("device_code", code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("repository_id", &repo_id)])?;
        if let Some(error) = result["error"].as_str() {
            poll_action(error, &mut interval, result["interval"].as_u64())?;
            continue;
        }
        let tokens = token_response(result)?;
        verify_scope(&client, &config, &tokens.access_token)?;
        store_tokens(context, &config, &tokens)?;
        let marker = context.state_root.join("auth-refresh.json");
        if marker.exists() { tree::safe_file(&marker)?; std::fs::remove_file(marker).map_err(|_| "maintenance.github.authorization_state_failed")?; }
        return Ok(());
    }
}

fn access_token(context: &ManagedContext, config: &UpdateConfig, client: &Client) -> MaintenanceResult<String> {
    let _lease = Lease::acquire(context, "github-auth.lock")?;
    let marker = context.state_root.join("auth-refresh.json");
    if marker.exists() { return Err("maintenance.github.refresh_result_unknown_reauthorize".into()); }
    let store = SystemProtectedSecretStore::new();
    let secret = store.load(&reference(context, config)?).map_err(|_| "maintenance.github.authorization_required")?;
    let mut tokens: Tokens = serde_json::from_slice(secret.expose()).map_err(|_| "maintenance.github.authorization_required")?;
    if tokens.expires_at_ms <= now_ms().saturating_add(60_000) {
        if tokens.refresh_expires_at_ms <= now_ms() { return Err("maintenance.github.authorization_expired".into()); }
        // Persistent marker is written before the one-shot refresh. A timeout or save failure cannot replay rotation.
        tokens = refresh_once(&marker, || {
            let result = post(client, "oauth/access_token", &[("client_id", config.client_id.as_deref().ok_or("maintenance.update.release_not_configured")?),
                ("grant_type", "refresh_token"), ("refresh_token", &tokens.refresh_token)])?;
            let replacement = token_response(result)?;
            verify_scope(client, config, &replacement.access_token)?;
            store_tokens(context, config, &replacement)?;
            Ok(replacement)
        })?;
    }
    verify_scope(client, config, &tokens.access_token)?;
    Ok(tokens.access_token)
}

pub(crate) fn authorized_release_token(context: &ManagedContext, client: &Client) -> MaintenanceResult<String> {
    let config = UpdateConfig::read(context)?;
    config.require_configured()?;
    access_token(context, &config, client)
}

fn bind_dependency_asset(asset: &Value, expected: &download::GithubWheelAsset) -> MaintenanceResult<()> {
    let digest = format!("sha256:{}", expected.sha256);
    if asset["id"].as_u64() != Some(expected.github_asset_id) || asset["state"] != "uploaded"
        || asset["name"].as_str() != Some(expected.name.as_str()) || asset["size"].as_u64() != Some(expected.size_bytes)
        || (!asset["digest"].is_null() && asset["digest"].as_str() != Some(digest.as_str())) {
        return Err("maintenance.dependencies.release_asset_binding_mismatch".into());
    }
    Ok(())
}

pub(crate) fn dependency_asset(client: &Client, expected: &download::GithubWheelAsset, token: &str)
    -> MaintenanceResult<reqwest::blocking::Response> {
    let path = format!("/repos/{}/releases/assets/{}", download::GITHUB_REPOSITORY, expected.github_asset_id);
    bind_dependency_asset(&api(client, token, &path)?, expected)?;
    download::get_asset(client, expected.github_asset_id, token)
}

fn refresh_once<T>(marker: &std::path::Path, rotate_and_save: impl FnOnce() -> MaintenanceResult<T>) -> MaintenanceResult<T> {
    if marker.exists() { return Err("maintenance.github.refresh_result_unknown_reauthorize".into()); }
    tree::write_json(marker, &serde_json::json!({"schema_version":1,"started_at_ms":now_ms()}))?;
    let saved = rotate_and_save()?;
    std::fs::remove_file(marker).map_err(|_| "maintenance.github.authorization_state_failed")?;
    Ok(saved)
}

#[derive(Deserialize)]
struct Release { draft: bool, assets: Vec<Asset> }
#[derive(Deserialize)]
struct Asset { id: u64, name: String, size: u64, state: String }

pub fn prepare_latest(context: &ManagedContext) -> MaintenanceResult<PreparedUpdate> {
    let config = UpdateConfig::read(context)?;
    config.require_configured()?;
    let client = download::client()?;
    let token = access_token(context, &config, &client)?;
    let release: Release = serde_json::from_value(api(&client, &token, &format!("/repos/{}/releases/latest", config.repository))?)
        .map_err(|_| "maintenance.update.release_invalid")?;
    if release.draft || release.assets.len() > 128 { return Err("maintenance.update.release_invalid".into()); }
    let mut assets = BTreeMap::new();
    for asset in &release.assets {
        if asset.state != "uploaded" || asset.id == 0 || assets.insert(asset.name.as_str(), asset).is_some() {
            return Err("maintenance.update.release_invalid".into());
        }
    }
    let note_asset = assets.get("update.json").ok_or("maintenance.update.signed_note_missing")?;
    let sig_asset = assets.get("update.json.minisig").ok_or("maintenance.update.signature_missing")?;
    if note_asset.size > package::MAX_NOTE || sig_asset.size > 4096 { return Err("maintenance.update.signed_note_invalid".into()); }
    let raw = download::bounded_body(download::get_asset(&client, note_asset.id, &token)?, package::MAX_NOTE)?;
    let signature = download::bounded_body(download::get_asset(&client, sig_asset.id, &token)?, 4096)?;
    let note = package::verify_note(&config, &raw, &signature)?;
    package::admit_source(context, &note)?;
    let _lease = Lease::acquire(context, "program-download.lock")?;
    package::require_prepare_space(context, &note)?;
    let mut paths = Vec::new();
    for part in &note.program.parts {
        let asset = assets.get(part.name.as_str()).ok_or("maintenance.update.part_missing")?;
        if asset.size != part.size_bytes { return Err("maintenance.update.asset_binding_mismatch".into()); }
        let descriptor = download::Download { name: part.name.clone(), url: String::new(), size_bytes: part.size_bytes, sha256: part.sha256.clone() };
        let path = match download::verified_cache(context, &descriptor)? {
            Some(path) => path,
            None => download::save_response(context, &descriptor, download::get_asset(&client, asset.id, &token)?)?,
        };
        paths.push(path);
    }
    package::prepare_verified(context, &note, &paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_flow_waits_and_slowdown_accumulates() {
        let mut interval = 5;
        poll_action("authorization_pending", &mut interval, None).unwrap();
        assert_eq!(interval, 5);
        poll_action("slow_down", &mut interval, Some(10)).unwrap();
        assert_eq!(interval, 10);
        poll_action("slow_down", &mut interval, None).unwrap();
        assert_eq!(interval, 15);
        assert!(poll_action("access_denied", &mut interval, None).is_err());
        assert!(poll_action("expired_token", &mut interval, None).is_err());
    }
    #[test]
    fn app_permissions_and_repository_are_exact_not_scope_claims() {
        let config = UpdateConfig { schema_version: 1, repository: download::GITHUB_REPOSITORY.into(), repository_id: Some(12),
            app_id: Some(3), client_id: Some("Iv1.fixture".into()), minisign_public_key: None };
        let mut installation = serde_json::json!({"total_count":1,"installations":[{"id":4,"app_id":3,"repository_selection":"selected",
            "permissions":{"contents":"read","metadata":"read"},"suspended_at":null}]});
        assert_eq!(installation_id(&config, &installation).unwrap(), 4);
        installation["installations"][0]["permissions"]["contents"] = Value::String("write".into());
        assert!(installation_id(&config, &installation).is_err());
        let mut repos = serde_json::json!({"total_count":1,"repositories":[{"id":12,"full_name":download::GITHUB_REPOSITORY,"private":true}]});
        assert!(validate_repositories(&config, &repos).is_ok());
        repos["total_count"] = Value::from(2);
        assert!(validate_repositories(&config, &repos).is_err());
    }
    #[test]
    fn publisher_wheel_asset_metadata_must_match_the_sealed_identity() {
        let artifact = download::GithubWheelAsset { github_asset_id: 11, name: "distance-0.1.3-py3-none-any.whl".into(),
            size_bytes: 100, sha256: "a".repeat(64) };
        let asset = serde_json::json!({"id":11, "name":artifact.name, "state":"uploaded", "size":100,
            "digest":format!("sha256:{}", artifact.sha256)});
        assert!(bind_dependency_asset(&asset, &artifact).is_ok());
        for (field, bad) in [("id", serde_json::json!(12)), ("name", serde_json::json!("other.whl")),
            ("state", serde_json::json!("starter")), ("size", serde_json::json!(101)), ("digest", serde_json::json!("sha256:wrong"))] {
            let mut wrong = asset.clone();
            wrong[field] = bad;
            assert_eq!(bind_dependency_asset(&wrong, &artifact).unwrap_err(), "maintenance.dependencies.release_asset_binding_mismatch");
        }
    }
    #[test]
    fn rejects_non_app_or_non_expiring_tokens_without_logging_them() {
        assert!(token_response(serde_json::json!({"access_token":"pat_fixture","scope":"repo","token_type":"bearer"})).is_err());
        assert!(token_response(serde_json::json!({"access_token":"ghu_fixture","scope":"","token_type":"bearer"})).is_err());
    }
    #[test]
    fn unknown_refresh_or_failed_save_cannot_be_replayed() {
        let root = std::env::temp_dir().join(format!("yc-refresh-test-{}", crate::new_session_id()));
        std::fs::create_dir(&root).unwrap();
        let marker = root.join("unknown.json");
        assert!(refresh_once::<()>(&marker, || Err("synthetic_network_result_unknown".into())).is_err());
        assert!(marker.is_file());
        assert!(refresh_once::<()>(&marker, || panic!("must not replay a consumed refresh token")).is_err());
        let saved = root.join("saved.json");
        assert_eq!(refresh_once(&saved, || Ok(7)).unwrap(),7);
        assert!(!saved.exists());
        let failed_save = root.join("save-failed.json");
        assert!(refresh_once::<()>(&failed_save, || Err("synthetic_credential_save_failed".into())).is_err());
        assert!(failed_save.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
