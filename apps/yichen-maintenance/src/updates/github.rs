use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::time::{Duration, Instant};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use reqwest::blocking::Client;
use yichen_identity::{ProtectedSecretRef, ProtectedSecretStore, SecretBytes};
use yichen_platform_credentials::SystemProtectedSecretStore;
use crate::{MaintenanceResult, managed::{ManagedContext, Lease, now_ms, download::{self, GitHubAsset}}, tree};
use super::{UpdateConfig, delta_acquire, delta_plan::{self, DeltaIndex}, network, package::{self, PreparedUpdate}};

mod preparation;
#[cfg(all(test, windows))]
mod public_023_rehearsal;

const API_TIMEOUT: Duration = Duration::from_secs(30);
const RELEASE_PAGE_SIZE: usize = 20;
const MAX_RELEASE_PAGES: usize = 100;
const HISTORY_BUDGET: Duration = Duration::from_secs(45);
const HISTORY_TIMEOUT: &str = "maintenance.update.release_history_timeout";
const DELTA_NOT_PUBLISHED: &str = "maintenance.update.delta_not_published";
pub(crate) const NO_SIGNED_SUCCESSOR: &str = "maintenance.update.no_signed_successor";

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

fn release_client(context: &ManagedContext) -> MaintenanceResult<Client> {
    network::configure(download::client_builder(), context)?.build().map_err(|_| "maintenance.download.client_failed".into())
}

fn post(client: &Client, endpoint: &str, parameters: &[(&str, &str)]) -> MaintenanceResult<Value> {
    let response = client.post(format!("https://github.com/login/{endpoint}")).header("Accept", "application/json")
        .form(parameters).timeout(API_TIMEOUT).send()
        .map_err(|error| download::request_error(&error, "maintenance.github.authorization_network_failed", download::REQUEST_TIMEOUT))?;
    let body = download::bounded_body(download::success(response)?, 16 * 1024)?;
    serde_json::from_slice(&body).map_err(|_| "maintenance.github.authorization_response_invalid".into())
}

fn api(client: &Client, token: &str, path: &str) -> MaintenanceResult<Value> {
    api_with_timeout(client, Some(token), path, API_TIMEOUT)
}

fn api_with_timeout(client: &Client, token: Option<&str>, path: &str, timeout: Duration) -> MaintenanceResult<Value> {
    let request = client.get(format!("https://api.github.com{path}"));
    let request = if let Some(token) = token { request.bearer_auth(token) } else { request };
    let response = request.header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", download::GITHUB_API_VERSION)
        .timeout(timeout).send()
        .map_err(|error| download::request_error(&error, "maintenance.github.api_network_failed", download::REQUEST_TIMEOUT))?;
    let response = download::success(response).map_err(|code| {
        if token.is_none() && code == download::GITHUB_ACCESS_DENIED { download::GITHUB_AUTH_REQUIRED.into() } else { code }
    })?;
    let bytes = download::bounded_body(response, 2 * 1024 * 1024)?;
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
    if repositories["total_count"] != 1 || repos.len() != 1 || !exact_repository(config, &repos[0]) {
        return Err("maintenance.github.single_release_repository_required".into());
    }
    Ok(())
}

fn exact_repository(config: &UpdateConfig, repo: &Value) -> bool {
    config.repository_id.is_some_and(|id| repo["id"].as_u64() == Some(id))
        && repo["full_name"].as_str() == Some(config.repository.as_str())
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
    authorize_with_code(context, |user_code| {
        println!("\u{8bf7}\u{6253}\u{5f00} https://github.com/login/device\u{ff0c}\u{8f93}\u{5165} {user_code}\u{3002}Ctrl+C \u{53d6}\u{6d88}\u{3002}\u{4ec5}\u{7533}\u{8bf7}\u{7248}\u{672c}\u{5e93}\u{8bfb}\u{53d6}\u{6743}\u{9650}\u{3002}");
        println!("Open https://github.com/login/device and enter {user_code}. Ctrl+C cancels. Only read access to the private release repository is requested.");
    })
}

pub use device_authorization::authorize_with_infallible_display as authorize_with_code;

pub fn authorize_in_session(context: &ManagedContext, show_code: impl FnOnce(&str) -> MaintenanceResult<()>,
    ensure_current: impl Fn() -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    device_authorization::authorize_with_code(context, show_code, ensure_current)
}

mod device_authorization {
    use super::{Duration, Instant, Lease, MaintenanceResult, ManagedContext, UpdateConfig, finish_device_authorization,
        poll_action, post, release_client, store_tokens, token_response, tree, verify_scope, wait_for_poll};

    pub fn authorize_with_infallible_display(context: &ManagedContext, show_code: impl FnOnce(&str)) -> MaintenanceResult<()> {
        authorize_with_code(context, |code| { show_code(code); Ok(()) }, || Ok(()))
    }

    // The forward owner review binds this item to the actual authorization writer.
    pub(super) fn authorize_with_code(context: &ManagedContext, show_code: impl FnOnce(&str) -> MaintenanceResult<()>,
        ensure_current: impl Fn() -> MaintenanceResult<()>) -> MaintenanceResult<()> {
        let config = UpdateConfig::read(context)?;
        config.require_configured()?;
        let _lease = Lease::acquire(context, "github-auth.lock")?;
        let client = release_client(context)?;
        let client_id = config.client_id.as_deref().ok_or("maintenance.update.release_not_configured")?;
        ensure_current()?;
        let device = post(&client, "device/code", &[("client_id", client_id), ("scope", "offline_access")])?;
        let code = device["device_code"].as_str().filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or("maintenance.github.device_response_invalid")?;
        let user_code = device["user_code"].as_str().filter(|s| s.len() == 9 && s.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'-'))
            .ok_or("maintenance.github.device_response_invalid")?;
        if device["verification_uri"] != "https://github.com/login/device" { return Err("maintenance.github.device_response_invalid".into()); }
        let expiry = device["expires_in"].as_u64().filter(|n| *n > 0 && *n <= 1800).ok_or("maintenance.github.device_response_invalid")?;
        let mut interval = device["interval"].as_u64().filter(|n| *n > 0 && *n <= 60).ok_or("maintenance.github.device_response_invalid")?;
        let deadline = Instant::now() + Duration::from_secs(expiry);
        ensure_current()?;
        show_code(user_code)?;
        loop {
            wait_for_poll(deadline, interval, &ensure_current)?;
            let repo_id = config.repository_id.ok_or("maintenance.update.release_not_configured")?.to_string();
            let result = post(&client, "oauth/access_token", &[("client_id", client_id), ("device_code", code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("repository_id", &repo_id)])?;
            if let Some(error) = result["error"].as_str() {
                poll_action(error, &mut interval, result["interval"].as_u64())?;
                continue;
            }
            let tokens = token_response(result)?;
            return finish_device_authorization(&ensure_current,
                || verify_scope(&client, &config, &tokens.access_token),
                || {
                    store_tokens(context, &config, &tokens)?;
                    let marker = context.state_root.join("auth-refresh.json");
                    if marker.exists() { tree::safe_file(&marker)?; std::fs::remove_file(marker).map_err(|_| "maintenance.github.authorization_state_failed")?; }
                    Ok(())
                });
        }
    }
}

fn wait_for_poll(deadline: Instant, interval: u64, ensure_current: &impl Fn() -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    let wake = Instant::now().checked_add(Duration::from_secs(interval))
        .filter(|wake| *wake < deadline).ok_or("maintenance.github.authorization_expired")?;
    loop {
        ensure_current()?;
        let now = Instant::now();
        if now >= deadline { return Err("maintenance.github.authorization_expired".into()); }
        if now >= wake { return Ok(()); }
        std::thread::sleep((wake - now).min(Duration::from_secs(1)));
    }
}

fn finish_device_authorization(ensure_current: &impl Fn() -> MaintenanceResult<()>,
    verify: impl FnOnce() -> MaintenanceResult<()>, save: impl FnOnce() -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    ensure_current()?;
    verify()?;
    // Scope verification does remote I/O. Admit local effects only after checking
    // the initiating desktop session again; never hold its lock over I/O.
    ensure_current()?;
    save()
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

fn refresh_once<T>(marker: &std::path::Path, rotate_and_save: impl FnOnce() -> MaintenanceResult<T>) -> MaintenanceResult<T> {
    if marker.exists() { return Err("maintenance.github.refresh_result_unknown_reauthorize".into()); }
    tree::write_json(marker, &serde_json::json!({"schema_version":1,"started_at_ms":now_ms()}))?;
    let saved = rotate_and_save()?;
    std::fs::remove_file(marker).map_err(|_| "maintenance.github.authorization_state_failed")?;
    Ok(saved)
}

#[derive(Deserialize)]
struct Release {
    #[serde(flatten)]
    listing: ReleaseListing,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct ReleaseListing { tag_name: String, draft: bool, prerelease: bool }

impl ReleaseListing {
    fn version(&self, stable_only: bool) -> Option<Version> {
        if self.draft || (stable_only && self.prerelease) { return None; }
        let version = Version::parse(self.tag_name.strip_prefix('v')?).ok()?;
        if stable_only && !stable_version(&version) { return None; }
        Some(version)
    }
}

fn stable_version(version: &Version) -> bool {
    version.pre.is_empty() && version.build.is_empty()
}

#[derive(Deserialize)]
struct Asset { id: u64, name: String, size: u64, state: String, digest: Option<String> }

fn release_index(release: Value, stable_only: bool) -> MaintenanceResult<(String, BTreeMap<String, Asset>)> {
    if !release.is_object() { return Err("maintenance.update.release_invalid".into()); }
    let release: Release = serde_json::from_value(release).map_err(|_| "maintenance.update.release_invalid")?;
    let tag_version = release.listing.version(stable_only).ok_or("maintenance.update.release_invalid")?.to_string();
    if release.assets.len() > 128 {
        return Err("maintenance.update.release_invalid".into());
    }
    let mut assets = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for asset in release.assets {
        if asset.state != "uploaded" || asset.id == 0 || !ids.insert(asset.id)
            || assets.insert(asset.name.clone(), asset).is_some() {
            return Err("maintenance.update.release_invalid".into());
        }
    }
    Ok((tag_version, assets))
}

fn read_signed_release(config: &UpdateConfig, release: Value, stable_only: bool,
    read_asset: impl FnMut(&str, &Asset) -> MaintenanceResult<Vec<u8>>,
) -> MaintenanceResult<SignedRelease> {
    let (version, assets) = release_index(release, stable_only)?;
    read_signed_controls(config, version, assets, read_asset)
}

const LOCAL_SETUP_VERSION: &str = "0.2.6";
const PREVIOUS_SETUP_ASSETS: [&str; 5] = [
    "YiChen-0.2.4-Internal-Test-Setup.exe", "program.zip.001", "program.zip.002", "program.zip.003",
    "YiChen-0.2.4-Notices-and-Sources.zip",
];

fn latest_for_check(config: &UpdateConfig, access: &ReleaseAccess, installed: &str, release: Value,
    read_asset: impl FnMut(&str, &Asset) -> MaintenanceResult<Vec<u8>>,
) -> MaintenanceResult<Option<SignedRelease>> {
    // This one retained public listing predates signed controls. It can explain
    // an unavailable offer, never prove currency, authorize repair or supply bytes.
    let retained = matches!(access, ReleaseAccess::Public) && installed == LOCAL_SETUP_VERSION
        && release.get("id").and_then(Value::as_u64) == Some(486_164_798);
    let (version, assets) = release_index(release, true)?;
    if retained && version == "0.2.4" && assets.len() == PREVIOUS_SETUP_ASSETS.len()
        && PREVIOUS_SETUP_ASSETS.iter().all(|name| assets.get(*name).is_some_and(|a| a.size > 0)) {
        return Ok(None);
    }
    read_signed_controls(config, version, assets, read_asset).map(Some)
}

fn read_signed_controls(config: &UpdateConfig, tag_version: String, assets: BTreeMap<String, Asset>,
    mut read_asset: impl FnMut(&str, &Asset) -> MaintenanceResult<Vec<u8>>,
) -> MaintenanceResult<SignedRelease> {
    use sha2::{Digest, Sha256};
    let mut read = |name: &str, missing: &str, limit| {
        let asset = assets.get(name).ok_or(missing)?;
        if asset.size == 0 || asset.size > limit { return Err("maintenance.update.signed_note_invalid".into()); }
        let bytes = read_asset(&tag_version, asset)?;
        if bytes.len() as u64 != asset.size { return Err("maintenance.update.asset_binding_mismatch".into()); }
        Ok::<_, String>(bytes)
    };
    let raw = read("update.json", "maintenance.update.signed_note_missing", package::MAX_NOTE)?;
    let signature = read("update.json.minisig", "maintenance.update.signature_missing", 4096)?;
    let note = package::verify_note(config, &raw, &signature)?;
    if note.version != tag_version { return Err("maintenance.update.release_tag_mismatch".into()); }
    Ok(SignedRelease { note, note_sha256: Sha256::digest(&raw).into(), assets })
}

#[cfg(test)]
fn bound_program_assets<'a>(note: &package::ReleaseNote, assets: &'a BTreeMap<String, Asset>)
    -> MaintenanceResult<Vec<&'a Asset>> {
    note.program.parts.iter().map(|part| {
        let asset = assets.get(&part.name).ok_or("maintenance.update.part_missing")?;
        if asset.size != part.size_bytes { return Err("maintenance.update.asset_binding_mismatch".into()); }
        Ok(asset)
    }).collect()
}

pub enum LatestUpdate {
    AlreadyCurrent,
    Prepared(PreparedUpdate),
}

fn refresh_context(context: &ManagedContext) -> MaintenanceResult<ManagedContext> {
    let fresh = ManagedContext::open(&context.installation_root)?;
    if fresh.resource_root != context.resource_root || fresh.build_id != context.build_id
        || fresh.version != context.version || fresh.data_root != context.data_root {
        return Err("maintenance.managed.active_build_changed".into());
    }
    Ok(fresh)
}

fn is_current_release(context: &ManagedContext, note: &package::ReleaseNote) -> MaintenanceResult<bool> {
    let fresh = refresh_context(context)?;
    if note.build_id != fresh.build_id { return Ok(false); }
    let release = crate::manifest::PortableRelease::read(&fresh.resource_root)?;
    if release.build_id.as_deref() != Some(note.build_id.as_str())
        || release.version != note.version
        || release.manifest_sha256() != Some(note.manifest_sha256.as_str()) {
        return Err("maintenance.update.current_release_binding_mismatch".into());
    }
    // A current version need not be healthy; repair is responsible for actual bytes.
    let mut locks = release.program_files.iter().filter(|file| file.path == crate::managed::deps::LOCK_FILE);
    if locks.next().map(|file| file.sha256.as_str()) != Some(note.dependency_lock_sha256.as_str()) || locks.next().is_some() {
        return Err("maintenance.update.current_release_binding_mismatch".into());
    }
    Ok(true)
}

struct SignedRelease {
    note: package::ReleaseNote,
    note_sha256: [u8; 32],
    assets: BTreeMap<String, Asset>,
}

impl SignedRelease {
    fn offer_id(&self, raw_index: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut offer = Sha256::new();
        offer.update(self.note_sha256);
        offer.update(Sha256::digest(raw_index));
        format!("{:x}", offer.finalize())
    }

    fn publishes_delta(&self) -> MaintenanceResult<bool> {
        let controls = [delta_plan::INDEX_NAME, delta_plan::SIGNATURE_NAME, delta_plan::MANIFEST_NAME];
        match controls.iter().filter(|name| self.assets.contains_key(**name)).count() {
            0 => Ok(false),
            3 => Ok(true),
            _ => Err("maintenance.update.delta_metadata_incomplete".into()),
        }
    }
}

enum ReleaseAccess { Public, Scoped(String) }

impl ReleaseAccess {
    fn token(&self) -> Option<&str> {
        match self { Self::Public => None, Self::Scoped(token) => Some(token) }
    }

    fn asset<'a>(&'a self, version: &'a str, asset: &'a Asset) -> GitHubAsset<'a> {
        match self {
            Self::Public => GitHubAsset::Public { version, name: &asset.name },
            Self::Scoped(token) => GitHubAsset::Scoped { id: asset.id, token },
        }
    }
}

fn release_access(config: &UpdateConfig, probe: impl FnOnce() -> MaintenanceResult<Value>,
    scoped_token: impl FnOnce() -> MaintenanceResult<String>) -> MaintenanceResult<ReleaseAccess> {
    config.validate()?;
    if config.repository_id.is_none() || config.minisign_public_key.is_none() {
        return Err("maintenance.update.release_not_configured".into());
    }
    match probe() {
        Ok(repo) if exact_repository(config, &repo) && repo["private"] == false => Ok(ReleaseAccess::Public),
        Ok(_) => Err("maintenance.github.single_release_repository_required".into()),
        Err(error) if error == download::GITHUB_AUTH_REQUIRED => {
            // No credential read, refresh, or state write on the public path.
            config.require_configured()?;
            scoped_token().map(ReleaseAccess::Scoped).map_err(|code| {
                if code == download::GITHUB_ACCESS_DENIED { download::GITHUB_AUTH_REQUIRED.into() } else { code }
            })
        }
        Err(error) => Err(error),
    }
}

struct ReleaseRepository {
    config: UpdateConfig,
    client: Client,
    access: ReleaseAccess,
    history_deadline: Cell<Option<Instant>>,
}

impl ReleaseRepository {
    fn open(context: &ManagedContext) -> MaintenanceResult<Self> {
        let config = UpdateConfig::read(context)?;
        let client = release_client(context)?;
        let access = release_access(&config,
            || api_with_timeout(&client, None, &format!("/repos/{}", config.repository), API_TIMEOUT),
            || access_token(context, &config, &client))?;
        Ok(Self { config, client, access, history_deadline: Cell::new(None) })
    }

    fn api(&self, path: &str) -> MaintenanceResult<Value> {
        let timeout = self.history_remaining()?.map_or(API_TIMEOUT, |remaining| remaining.min(API_TIMEOUT));
        let result = api_with_timeout(&self.client, self.access.token(), &format!("/repos/{}/releases{path}", self.config.repository), timeout);
        self.history_remaining()?;
        result
    }

    fn asset(&self, version: &str, asset: &Asset) -> MaintenanceResult<Vec<u8>> {
        self.history_remaining()?;
        let result = download::get_asset(&self.client, self.access.asset(version, asset), self.history_deadline.get())
            .map_err(|error| if error == download::ASSET_METADATA_TIMEOUT { HISTORY_TIMEOUT.into() } else { error })
            .and_then(|response| download::bounded_body(response, asset.size));
        self.history_remaining()?;
        result
    }

    fn history_remaining(&self) -> MaintenanceResult<Option<Duration>> {
        self.history_deadline.get().map(|end| {
            end.checked_duration_since(Instant::now()).filter(|remaining| !remaining.is_zero())
                .ok_or_else(|| HISTORY_TIMEOUT.into())
        }).transpose()
    }

    fn signed(&self, path: &str, stable_only: bool) -> MaintenanceResult<SignedRelease> {
        read_signed_release(&self.config, self.api(path)?, stable_only, |version, asset| self.asset(version, asset))
    }

    fn signed_version(&self, version: &Version, stable_only: bool) -> MaintenanceResult<SignedRelease> {
        exact_tag_release(version, |path| self.signed(path, stable_only))
    }

    fn history(&self, installed: &Version, latest: &Version) -> MaintenanceResult<Vec<Version>> {
        self.history_deadline.set(Some(Instant::now() + HISTORY_BUDGET));
        release_history(installed, latest, |page| {
            // Construct every request locally; never send the bearer to a URL from a Link header.
            self.api(&format!("?per_page={RELEASE_PAGE_SIZE}&page={page}"))
        })
    }
}

fn exact_tag_release(version: &Version, read: impl FnOnce(&str) -> MaintenanceResult<SignedRelease>)
    -> MaintenanceResult<SignedRelease> {
    let release = read(&format!("/tags/v{version}"))?;
    if release.note.version != version.to_string() { return Err("maintenance.update.release_tag_mismatch".into()); }
    Ok(release)
}

fn release_history(installed: &Version, latest: &Version, mut read_page: impl FnMut(usize) -> MaintenanceResult<Value>)
    -> MaintenanceResult<Vec<Version>> {
    let mut found = BTreeSet::new();
    for page in 1..=MAX_RELEASE_PAGES {
        let value = read_page(page)?;
        let rows = value.as_array().filter(|rows| rows.len() <= RELEASE_PAGE_SIZE)
            .ok_or("maintenance.update.release_history_invalid")?;
        for row in rows {
            if !row.is_object() { return Err("maintenance.update.release_history_invalid".into()); }
            let listing = ReleaseListing::deserialize(row).map_err(|_| "maintenance.update.release_history_invalid")?;
            if let Some(version) = listing.version(true)
                && version.cmp_precedence(installed).is_gt() && version < *latest
                && !found.insert(version)
            {
                return Err("maintenance.update.release_history_changed".into());
            }
        }
        if rows.len() < RELEASE_PAGE_SIZE { return Ok(found.into_iter().rev().collect()); }
    }
    Err("maintenance.update.release_history_limit".into())
}

#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum UpdateCheck {
    Current { version: String },
    NoSignedSuccessor { version: String },
    LocalRepairOnly { version: String },
    Available { version: String, build_id: String, offer_id: String, notice: String, known_risks: Vec<String>, download_bytes: Option<u64> },
}

pub fn check_latest(context: &ManagedContext) -> MaintenanceResult<UpdateCheck> {
    let repository = ReleaseRepository::open(context)?;
    checked_upgrade(context, discover_upgrade(context, &repository))
}

fn checked_upgrade(context: &ManagedContext, discovery: MaintenanceResult<Option<(SignedRelease, SignedDelta)>>)
    -> MaintenanceResult<UpdateCheck> {
    match discovery {
        Ok(Some((release, delta))) => {
            let bytes = delta_acquire::projected_download(context, &delta.index)?;
            Ok(delta.available(release.note, Some(bytes)))
        }
        Ok(None) => Ok(UpdateCheck::Current { version: context.version.clone() }),
        Err(error) if error == NO_SIGNED_SUCCESSOR => Ok(UpdateCheck::NoSignedSuccessor { version: context.version.clone() }),
        Err(error) => Err(error),
    }
}

fn read_version(value: &str) -> MaintenanceResult<Version> {
    Version::parse(value).map_err(|_| "maintenance.update.version_invalid".into())
}

type SignedRoute = BTreeMap<(String, Option<String>), Version>;

fn route_destination(routes: &SignedRoute, note: &package::ReleaseNote, version: &Version) -> Version {
    let unbound = routes.get(&(note.build_id.clone(), None));
    let exact = routes.get(&(note.build_id.clone(), Some(note.manifest_sha256.clone())));
    unbound.into_iter().chain(exact).max().unwrap_or(version).clone()
}

fn record_route(routes: &mut SignedRoute, note: &package::ReleaseNote, destination: &Version) {
    for source in &note.supported_sources {
        let key = (source.clone(), note.source_manifest_sha256.clone());
        match routes.entry(key) {
            std::collections::btree_map::Entry::Occupied(mut row) if row.get() < destination => {
                row.insert(destination.clone());
            }
            std::collections::btree_map::Entry::Vacant(row) => { row.insert(destination.clone()); }
            _ => {}
        }
    }
}

fn direct_edge(context: &ManagedContext, note: &package::ReleaseNote) -> MaintenanceResult<bool> {
    match package::admit_source(context, note) {
        Ok(()) => Ok(true),
        Err(error) if error == "maintenance.update.source_not_supported" => Ok(false),
        Err(error) => Err(error),
    }
}

enum LocalSupport<T> { Admitted(T), Incompatible(String) }

enum ImmediateHop { NoSignedEdge, MissingDelta, Indexed }

fn immediate_hop(context: &ManagedContext, note: &package::ReleaseNote, has_delta: bool)
    -> MaintenanceResult<ImmediateHop> {
    Ok(if !direct_edge(context, note)? { ImmediateHop::NoSignedEdge }
        else if has_delta { ImmediateHop::Indexed } else { ImmediateHop::MissingDelta })
}

fn discover_upgrade(context: &ManagedContext, repository: &ReleaseRepository)
    -> MaintenanceResult<Option<(SignedRelease, SignedDelta)>> {
    let latest = latest_for_check(&repository.config, &repository.access, &context.version,
        repository.api("/latest")?, |version, asset| repository.asset(version, asset))?.ok_or(NO_SIGNED_SUCCESSOR)?;
    let selection = select_upgrade(context, latest, |installed, latest| repository.history(installed, latest),
        |version| repository.signed_version(version, true), |release| {
            let delta = SignedDelta::read(repository, release)?;
            match delta.require_transition(context) {
                Ok(()) => Ok(LocalSupport::Admitted(delta)),
                Err(error) if transition_not_supported(&error) => Ok(LocalSupport::Incompatible(error)),
                Err(error) => Err(error),
            }
        });
    repository.history_remaining()?;
    selection
}

fn transition_not_supported(error: &str) -> bool {
    matches!(error, "maintenance.compatible_combination_not_approved"
        | "maintenance.owner_migration_requires_supported_validator"
        | "maintenance.startup_protocol_transition_not_approved"
        | "maintenance.release_channel_not_supported"
        | "maintenance.formal_upgrade_review_required")
}

fn select_upgrade<T>(context: &ManagedContext, latest: SignedRelease,
    read_history: impl FnOnce(&Version, &Version) -> MaintenanceResult<Vec<Version>>,
    mut read_release: impl FnMut(&Version) -> MaintenanceResult<SignedRelease>,
    mut inspect: impl FnMut(&SignedRelease) -> MaintenanceResult<LocalSupport<T>>,
) -> MaintenanceResult<Option<(SignedRelease, T)>> {
    if is_current_release(context, &latest.note)? { return Ok(None); }
    let installed = read_version(&context.version)?;
    let newest = read_version(&latest.note.version)?;
    match newest.cmp_precedence(&installed) {
        std::cmp::Ordering::Less => return Err(NO_SIGNED_SUCCESSOR.into()),
        std::cmp::Ordering::Equal => return Err("maintenance.update.higher_version_required".into()),
        std::cmp::Ordering::Greater => {}
    }
    let latest_has_delta = latest.publishes_delta()?;
    let mut incompatible = match immediate_hop(context, &latest.note, latest_has_delta)? {
        ImmediateHop::NoSignedEdge => None,
        ImmediateHop::MissingDelta => Some(DELTA_NOT_PUBLISHED.to_owned()),
        ImmediateHop::Indexed => match inspect(&latest)? {
            LocalSupport::Admitted(delta) => return Ok(Some((latest, delta))),
            LocalSupport::Incompatible(error) => Some(error),
        },
    };

    // Walk signed notes backward so a newer dead end does not displace a hop
    // to a higher destination. Only the immediate hop is locally executable.
    let mut routes = SignedRoute::new();
    if latest_has_delta { record_route(&mut routes, &latest.note, &newest); }
    let mut seen_builds = BTreeSet::from([latest.note.build_id]);
    let mut fallback = Vec::new();
    for version in read_history(&installed, &newest)? {
        let release = read_release(&version)?;
        if release.note.version != version.to_string() || release.note.build_id == context.build_id
            || !seen_builds.insert(release.note.build_id.clone()) {
            return Err("maintenance.update.release_history_invalid".into());
        }
        // Old whole-archive releases can coexist in the repository. A signed
        // source edge via one of these is not an online file-delta route.
        let has_delta = release.publishes_delta()?;
        let hop = immediate_hop(context, &release.note, has_delta)?;
        if matches!(hop, ImmediateHop::MissingDelta) { incompatible.get_or_insert_with(|| DELTA_NOT_PUBLISHED.into()); }
        if !has_delta { continue; }
        let destination = route_destination(&routes, &release.note, &version);
        record_route(&mut routes, &release.note, &destination);
        if !matches!(hop, ImmediateHop::Indexed) { continue; }
        if destination == newest {
            match inspect(&release)? {
                LocalSupport::Admitted(delta) => return Ok(Some((release, delta))),
                LocalSupport::Incompatible(error) => { incompatible.get_or_insert(error); }
            }
        } else {
            fallback.push((destination, version, release));
        }
    }
    fallback.sort_by(|one, other| (&other.0, &other.1).cmp(&(&one.0, &one.1)));
    for (_, _, release) in fallback {
        match inspect(&release)? {
            LocalSupport::Admitted(delta) => return Ok(Some((release, delta))),
            LocalSupport::Incompatible(error) => { incompatible.get_or_insert(error); }
        }
    }
    Err(incompatible.unwrap_or_else(|| "maintenance.update.source_not_supported".into()))
}

pub fn prepare_latest(context: &ManagedContext) -> MaintenanceResult<LatestUpdate> {
    let repository = ReleaseRepository::open(context)?;
    let Some((release, delta)) = discover_upgrade(context, &repository)? else {
        return Ok(LatestUpdate::AlreadyCurrent);
    };
    prepare_online(context, &repository, &release, &delta)
}

#[cfg(windows)]
pub(super) fn prepare_reviewed_latest(context: &ManagedContext, expected_version: &str,
    expected_build_id: &str, offer_id: &str) -> MaintenanceResult<LatestUpdate> {
    let repository = ReleaseRepository::open(context)?;
    let release = reviewed_release(context, expected_version, expected_build_id, |version| repository.signed_version(version, true))?;
    let delta = SignedDelta::read(&repository, &release)?;
    delta.require_offer(Some(offer_id))?;
    prepare_online(context, &repository, &release, &delta)
}

#[cfg(any(windows, test))]
fn reviewed_release(context: &ManagedContext, expected_version: &str, expected_build_id: &str,
    read: impl FnOnce(&Version) -> MaintenanceResult<SignedRelease>) -> MaintenanceResult<SignedRelease> {
    let version = read_version(expected_version)?;
    if !stable_version(&version) { return Err("maintenance.update.offer_changed".into()); }
    let release = read(&version)?;
    if release.note.version != expected_version || release.note.build_id != expected_build_id {
        return Err("maintenance.update.offer_changed".into());
    }
    package::admit_source(context, &release.note)?;
    Ok(release)
}

fn prepare_online(context: &ManagedContext, repository: &ReleaseRepository, release: &SignedRelease,
    delta: &SignedDelta) -> MaintenanceResult<LatestUpdate> {
    prepare_online_with(context, release, delta, |asset, offset, size| delta.fetch(repository, release, asset, offset, size))
}

fn prepare_online_with<R: Read>(context: &ManagedContext, release: &SignedRelease, delta: &SignedDelta,
    fetch: impl FnMut(&str, u64, u64) -> MaintenanceResult<R>) -> MaintenanceResult<LatestUpdate> {
    let _lease = Lease::acquire(context, "program-download.lock")?;
    let preparation = preparation::BoundPreparation::bind(context, &release.note, &delta.release)?;
    let archive = delta_acquire::acquire(preparation.source(), &release.note, &delta.index, &delta.manifest, fetch)?;
    preparation.prepare(archive).map(LatestUpdate::Prepared)
}

struct SignedDelta {
    index: DeltaIndex,
    manifest: Vec<u8>,
    release: crate::manifest::PortableRelease,
    offer_id: String,
}

impl SignedDelta {
    fn read(repository: &ReleaseRepository, signed: &SignedRelease) -> MaintenanceResult<Self> {
        Self::read_from(&repository.config, signed, |asset| repository.asset(&signed.note.version, asset))
    }

    fn read_from(config: &UpdateConfig, signed: &SignedRelease,
        mut read_asset: impl FnMut(&Asset) -> MaintenanceResult<Vec<u8>>) -> MaintenanceResult<Self> {
        if !signed.publishes_delta()? { return Err(DELTA_NOT_PUBLISHED.into()); }
        let mut asset = |name: &str, limit: u64| -> MaintenanceResult<Vec<u8>> {
            let asset = signed.assets.get(name).ok_or(DELTA_NOT_PUBLISHED)?;
            if asset.size == 0 || asset.size > limit { return Err("maintenance.update.asset_binding_mismatch".into()); }
            let raw = read_asset(asset)?;
            if raw.len() as u64 != asset.size { return Err("maintenance.update.asset_binding_mismatch".into()); }
            Ok(raw)
        };
        let raw = asset(delta_plan::INDEX_NAME, delta_plan::MAX_INDEX)?;
        let signature = asset(delta_plan::SIGNATURE_NAME, delta_plan::MAX_SIGNATURE)?;
        let index = delta_plan::verify_index(config, &signed.note, &raw, &signature)?;
        for expected in index.assets() {
            // Optional GitHub digest cannot replace the publisher's signature or
            // hashes of all consumed member bytes. Reject a conflicting binding.
            if signed.assets.get(&expected.name).is_none_or(|asset| asset.size != expected.size_bytes
                || asset.digest.as_deref().is_some_and(|digest| digest.strip_prefix("sha256:") != Some(&expected.sha256))) {
                return Err("maintenance.update.asset_binding_mismatch".into());
            }
        }
        let manifest = asset(delta_plan::MANIFEST_NAME, index.target().manifest_size_bytes)?;
        let release = index.bind_manifest(&signed.note, &manifest)?;
        Ok(Self { index, manifest, release, offer_id: signed.offer_id(&raw) })
    }

    fn available(self, note: package::ReleaseNote, download_bytes: Option<u64>) -> UpdateCheck {
        UpdateCheck::Available { version: note.version, build_id: note.build_id, offer_id: self.offer_id,
            notice: note.notice, known_risks: note.known_risks, download_bytes }
    }

    fn require_offer(&self, expected: Option<&str>) -> MaintenanceResult<()> {
        if expected.is_some_and(|id| id != self.offer_id) { return Err("maintenance.update.offer_changed".into()); }
        Ok(())
    }

    fn require_transition(&self, context: &ManagedContext) -> MaintenanceResult<()> {
        let fresh = refresh_context(context)?;
        let current = crate::manifest::PortableRelease::read(&fresh.resource_root)?;
        self.release.validate_program_only_transition(&current)
    }

    fn fetch(&self, repository: &ReleaseRepository, release: &SignedRelease, name: &str, offset: u64, size: u64)
        -> MaintenanceResult<reqwest::blocking::Response> {
        let asset = release.assets.get(name).ok_or(DELTA_NOT_PUBLISHED)?;
        download::get_asset_range(&repository.client, repository.access.asset(&release.note.version, asset), offset, size, asset.size)
    }
}

fn require_repair_target(context: &ManagedContext, note: &package::ReleaseNote) -> MaintenanceResult<()> {
    let fresh = refresh_context(context)?;
    let release = crate::manifest::PortableRelease::read(&fresh.resource_root)?;
    if note.build_id != fresh.build_id || note.version != fresh.version
        || release.manifest_sha256() != Some(note.manifest_sha256.as_str()) {
        return Err("maintenance.repair.exact_installed_release_required".into());
    }
    // Damaged program members are the purpose of repair. Only the signed release
    // identity must match; checking their current hashes here would prevent repair.
    Ok(())
}

fn signed_repair(context: &ManagedContext, repository: &ReleaseRepository) -> MaintenanceResult<SignedRelease> {
    let version = read_version(&context.version)?;
    let release = repository.signed_version(&version, false)?;
    require_repair_target(context, &release.note)?;
    Ok(release)
}

pub fn check_exact_repair(context: &ManagedContext) -> MaintenanceResult<UpdateCheck> {
    if context.version == LOCAL_SETUP_VERSION {
        return Ok(UpdateCheck::LocalRepairOnly { version: context.version.clone() });
    }
    let repository = ReleaseRepository::open(context)?;
    let release = signed_repair(context, &repository)?;
    Ok(SignedDelta::read(&repository, &release)?.available(release.note, None))
}

#[cfg(windows)]
pub(crate) fn run_online_repair(context: &ManagedContext, offer_id: Option<&str>,
    ask: impl FnMut(crate::repair::RepairPrompt<'_>) -> MaintenanceResult<bool>) -> MaintenanceResult<bool> {
    if context.version == LOCAL_SETUP_VERSION { return Err("maintenance.repair.local_setup_only".into()); }
    let repository = ReleaseRepository::open(context)?;
    let release = signed_repair(context, &repository)?;
    let delta = SignedDelta::read(&repository, &release)?;
    delta.require_offer(offer_id)?;
    let _lease = Lease::acquire(context, "program-download.lock")?;
    require_repair_target(context, &release.note)?;
    let mut scratch = vec![0; 1024 * 1024];
    let mut ranges = delta_acquire::RangeRequests::new(|asset, offset, size| delta.fetch(&repository, &release, asset, offset, size));
    let wait = if offer_id.is_some() { Duration::from_secs(180) } else { Duration::ZERO };
    crate::repair::run_signed_delta(context, &delta.release, delta.manifest.len() as u64, wait, ask, |path, write| {
        if path == crate::manifest::RELEASE_MANIFEST { return write(&delta.manifest); }
        let files = delta.index.files();
        let file = &files[files.binary_search_by(|file| file.path.as_str().cmp(path))
            .map_err(|_| "maintenance.update.delta_file_not_admitted")?];
        if file.size_bytes == 0 { return Ok(()); }
        crate::installer_upgrade::progress::stage("downloading_update");
        ranges.single(file, &mut scratch, write)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Genuine prehashed minisign vector generated solely for this 11-byte transport fixture.
    const FIXTURE_KEY: &str = "RWRmaXh0dXJlMaaZ6jIa+pg3BaQkw5z1y/t8aNbRjucVAHVhNLHp5/M4";
    const FIXTURE_NOTE: &[u8] = br#"{"schema_version":1,"platform":"windows-x86_64","version":"0.2.0","build_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","supported_sources":["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"],"source_manifest_sha256":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff","notice":"Synthetic release only","known_risks":[],"preserve_policy":"all_user_data_and_external_dependencies","user_data_changes":[],"official_provider_ids":["beichen.sequence.authoring_guide","beichen.hub.operating_guide","yichen.framework.operating_guide","beichen.data_chart.design","beichen.media.reading"],"dependency_lock_sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","manifest_sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","program":{"format":"7zip_split_zip","name":"program.zip","size_bytes":11,"sha256":"da83f63e1a473003712c18f5afc5a79044221943d1083c7c5a7ac7236d85e8d2","expanded_size_bytes":20,"parts":[{"name":"program.zip.001","size_bytes":5,"sha256":"a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e"},{"name":"program.zip.002","size_bytes":6,"sha256":"16367aacb67a4a017c8da8ab95682ccb390863780f7114dda0a0e0c55644c7c4"}]}}"#;
    const FIXTURE_SIG: &[u8] = concat!("untrusted comment: test-only key\n",
        "RURmaXh0dXJlMc92ZhXXGLO98KHMN+dAcCCET2zkt5VF9PcV1IytQH5u7lZ4lBa5fr831grYkjLIVJh5tcqEOgBFrF6IYISvmgM=\n",
        "trusted comment: test-only GitHub release fixture\n",
        "P2GGxBCiCSrvlQYSkdkxgHux8Kga71eci7AmBmNt5TCi6z55AOIOsbjZ3qHsd6DQY4apgqEZRjuQjCfoEfO3Aw==\n").as_bytes();

    fn release_fixture() -> (UpdateConfig, Value) {
        let config = UpdateConfig { schema_version: 1, repository: download::GITHUB_REPOSITORY.into(), repository_id: None,
            app_id: None, client_id: None, minisign_public_key: Some(FIXTURE_KEY.into()) };
        let response = serde_json::json!({"tag_name": "v0.2.0", "draft": false, "prerelease": false, "assets": [
            {"id": 9, "name": "program.zip.002", "size": 6, "state": "uploaded"},
            {"id": 4, "name": "update.json", "size": FIXTURE_NOTE.len(), "state": "uploaded"},
            {"id": 5, "name": "update.json.minisig", "size": FIXTURE_SIG.len(), "state": "uploaded"},
            {"id": 8, "name": "program.zip.001", "size": 5, "state": "uploaded"}
        ]});
        (config, response)
    }

    fn fixture_metadata(_: &str, asset: &Asset) -> MaintenanceResult<Vec<u8>> {
        let bytes = match asset.id { 4 => FIXTURE_NOTE, 5 => FIXTURE_SIG, _ => panic!("payload before admission") };
        assert_eq!(asset.size as usize, bytes.len());
        Ok(bytes.to_vec())
    }

    #[test]
    fn signed_github_fixture_binds_both_volumes_in_signed_order_and_rejects_wrong_source() {
        let (config, response) = release_fixture();
        let mut seen = Vec::new();
        let signed = read_signed_release(&config, response, true, |version, asset| {
            assert_eq!(version, "0.2.0");
            seen.push(asset.id);
            fixture_metadata(version, asset)
        }).unwrap();
        assert_eq!(seen, [4, 5]);
        let volumes = bound_program_assets(&signed.note, &signed.assets).unwrap();
        assert_eq!(volumes.iter().map(|asset| asset.id).collect::<Vec<_>>(), [8, 9]);
        let fixture = InstalledFixture::new();
        assert!(!direct_edge(&fixture.context, &signed.note).unwrap());
        assert!(!fixture.context.state_root.exists());
        assert!(!fixture.context.data_root.exists());
    }

    #[test]
    fn confirmed_offer_binds_exact_signed_note_bytes_and_raw_index() {
        use sha2::{Digest, Sha256};
        let (config, response) = release_fixture();
        let signed = read_signed_release(&config, response, true, fixture_metadata).unwrap();
        assert_eq!(signed.note_sha256, <[u8; 32]>::from(Sha256::digest(FIXTURE_NOTE)));
        let confirmed = signed.offer_id(b"index");
        assert_ne!(confirmed, signed.offer_id(b"index\n"));
        // Same parsed note, but independently signed different publisher bytes must need fresh confirmation.
        let pretty = serde_json::to_vec_pretty(&signed.note).unwrap();
        let other = SignedRelease { note_sha256: Sha256::digest(pretty).into(), ..signed };
        assert_ne!(confirmed, other.offer_id(b"index"));
    }

    #[test]
    fn github_fixture_rejects_tampered_note_short_signature_and_bad_volume_set() {
        let (config, response) = release_fixture();
        for (id_to_change, truncate, failure) in [(4, false, "maintenance.update.signature_invalid"),
            (5, true, "maintenance.update.asset_binding_mismatch")] {
            assert_eq!(read_signed_release(&config, response.clone(), true, |version, asset| {
                let mut bytes = fixture_metadata(version, asset)?;
                if asset.id == id_to_change {
                    if truncate { bytes.pop(); } else { bytes[1] ^= 1; }
                }
                Ok(bytes)
            }).err().unwrap(), failure);
        }
        for (remove, failure) in [(true, "maintenance.update.part_missing"), (false, "maintenance.update.asset_binding_mismatch")] {
            let mut bad = response.clone();
            if remove { bad["assets"].as_array_mut().unwrap().remove(0); }
            else { bad["assets"][0]["size"] = 5.into(); }
            let signed = read_signed_release(&config, bad, true, fixture_metadata).unwrap();
            assert_eq!(bound_program_assets(&signed.note, &signed.assets).err().unwrap(), failure);
        }
    }

    #[test]
    fn github_fixture_rejects_unpublished_release_or_aliased_assets_without_reads() {
        let (config, response) = release_fixture();
        for field in ["draft", "prerelease", "id", "name", "state"] {
            let mut bad = response.clone();
            match field {
                "draft" | "prerelease" => bad[field] = true.into(),
                "state" => bad["assets"][0][field] = "new".into(),
                _ => bad["assets"][0][field] = bad["assets"][1][field].clone(),
            }
            assert_eq!(read_signed_release(&config, bad, true, |_, _| panic!("read before GitHub asset admission"))
                .err().unwrap(), "maintenance.update.release_invalid", "{field}");
        }
        let mut exact_repair = response;
        exact_repair["prerelease"] = true.into();
        assert!(read_signed_release(&config, exact_repair, false, fixture_metadata).is_ok());
    }

    #[test]
    fn public_latest_without_a_signed_note_does_not_request_authorization_or_payload() {
        let (mut config, _) = release_fixture();
        config.repository_id = Some(12);
        let repo = serde_json::json!({"id":12,"full_name":download::GITHUB_REPOSITORY,"private":false});
        assert!(matches!(release_access(&config, || Ok(repo), || panic!("public access must not touch credentials")),
            Ok(ReleaseAccess::Public)));
        let latest = serde_json::json!({"tag_name":"v0.2.4","draft":false,"prerelease":false,"assets":[
            {"id":1,"name":"YiChen-Setup.exe","size":1024,"state":"uploaded"}
        ]});
        assert_eq!(read_signed_release(&config, latest, true, |_, _| panic!("no payload before a signed offer"))
            .err().as_deref(), Some("maintenance.update.signed_note_missing"));
    }

    #[test]
    fn setup_026_retained_public_listing_is_neither_a_signed_offer_nor_current() {
        let (config, signed) = release_fixture();
        let listing = serde_json::json!({"id":486164798,"tag_name":"v0.2.4","draft":false,"prerelease":false,
            "assets":PREVIOUS_SETUP_ASSETS.iter().enumerate().map(|(i,name)|
                serde_json::json!({"id":i+1,"name":name,"size":1024,"state":"uploaded"})).collect::<Vec<_>>()});
        let check = |access: &ReleaseAccess, version: &str, raw| {
            latest_for_check(&config, access, version, raw, |_, _| panic!("unexpected offer or payload read"))
        };
        assert!(check(&ReleaseAccess::Public, "0.2.6", listing.clone()).unwrap().is_none());
        for (access, version) in [(ReleaseAccess::Scoped("fixture".into()), "0.2.6"), (ReleaseAccess::Public, "0.2.7")] {
            assert_eq!(check(&access, version, listing.clone()).err().as_deref(), Some("maintenance.update.signed_note_missing"));
        }
        for case in ["newer", "unknown", "draft", "prerelease", "duplicate", "incomplete", "signature", "delta", "absent"] {
            let mut changed = listing.clone();
            match case {
                "newer" => changed["tag_name"] = "v0.2.7".into(),
                "unknown" => changed["id"] = 10.into(),
                "draft" => changed["draft"] = true.into(),
                "prerelease" => changed["prerelease"] = true.into(),
                "duplicate" => changed["assets"][2]["id"] = 1.into(),
                "incomplete" => changed["assets"][0]["size"] = 0.into(),
                "signature" => changed["assets"][0]["name"] = "update.json.minisig".into(),
                "delta" => changed["assets"][0]["name"] = delta_plan::INDEX_NAME.into(),
                _ => { changed["assets"].as_array_mut().unwrap().pop(); }
            }
            assert!(check(&ReleaseAccess::Public, "0.2.6", changed).is_err(), "{case}");
        }
        assert!(latest_for_check(&config, &ReleaseAccess::Public, "0.2.6", signed, fixture_metadata).unwrap().is_some());
    }

    #[cfg(windows)]
    #[test]
    fn setup_026_repair_has_no_remote_lookup_or_offer() {
        let mut fixture = InstalledFixture::new();
        fixture.context.version = "0.2.6".into();
        assert!(matches!(check_exact_repair(&fixture.context), Ok(UpdateCheck::LocalRepairOnly { .. })));
        let result = run_online_repair(&fixture.context, Some("stale"), |_| panic!("stale repair request"));
        assert_eq!(result.unwrap_err(), "maintenance.repair.local_setup_only");
    }

    #[test]
    fn signed_note_version_must_match_the_release_tag() {
        let (config, mut response) = release_fixture();
        response["tag_name"] = "v0.2.1".into();
        assert_eq!(read_signed_release(&config, response, true, fixture_metadata).err().unwrap(),
            "maintenance.update.release_tag_mismatch");
    }

    struct InstalledFixture { root: std::path::PathBuf, context: ManagedContext, note: package::ReleaseNote }
    impl InstalledFixture {
        fn new() -> Self {
            Self::at("0.1.4")
        }

        fn at(version: &str) -> Self {
            use crate::manifest::{PortableRelease, RELEASE_MANIFEST, sha256_file};
            use std::sync::atomic::{AtomicUsize, Ordering};
            static FIXTURE_SEQUENCE: AtomicUsize = AtomicUsize::new(0);
            let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("yc-current-release-{}-{sequence}", crate::new_session_id()));
            std::fs::create_dir(&root).unwrap();
            let program = root.join("program");
            std::fs::create_dir(&program).unwrap();
            use crate::manifest::fast_program::{STARTUP_MEMBERS, BROWSER_RUNTIME_MEMBERS};
            for name in STARTUP_MEMBERS.into_iter().chain(BROWSER_RUNTIME_MEMBERS).chain([crate::managed::deps::LOCK_FILE]) {
                let path = program.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"synthetic only; never executable").unwrap();
            }
            tree::write_json(&program.join(RELEASE_MANIFEST), &serde_json::json!({
                "schema_version":1,"product":"\u{6613}\u{8fb0}","version":version,"platform":"windows-x86_64",
                "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate",
                "package_profile":"test","model_assets":"not-staged","temporary_auth_bypass_capable":false,
                "runtime_directories":["runtime/file-worker","runtime/beichen-sidecar","runtime/llm-workbench-sidecar",
                    "runtime/ocr-runtime","runtime/postgresql","runtime/webview2"]})).unwrap();
            PortableRelease::seal(&program, "2026-11-08T00:00:00Z".into(), None).unwrap();
            let context = ManagedContext::open(&program.canonicalize().unwrap()).unwrap();
            let note = package::ReleaseNote {
                schema_version:1, platform:"windows-x86_64".into(), version:context.version.clone(),
                build_id:context.build_id.clone(), supported_sources:vec![],
                source_manifest_sha256:None,
                notice:"Synthetic update".into(), known_risks:vec![],
                preserve_policy:"all_user_data_and_external_dependencies".into(), user_data_changes:vec![],
                official_provider_ids:crate::updates::OFFICIAL_IDS.iter().map(|s| s.to_string()).collect(),
                dependency_lock_sha256:sha256_file(&program.join(crate::managed::deps::LOCK_FILE)).unwrap(),
                manifest_sha256:sha256_file(&program.join(RELEASE_MANIFEST)).unwrap(),
                program:package::ProgramArchive { format:"zip".into(), name:"program.zip".into(), size_bytes:1,
                    sha256:"e".repeat(64), expanded_size_bytes:2,
                    parts:vec![package::ProgramPart {name:"program.zip".into(), size_bytes:1, sha256:"e".repeat(64)}] },
            };
            note.validate().unwrap();
            Self { root, context, note }
        }
    }
    impl Drop for InstalledFixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); }
    }

    #[cfg(windows)]
    #[test]
    fn bound_maintenance_helper_preserves_startup_readback_and_excludes_writers() {
        use crate::manifest::{fast_program, HELPER_PATH};
        let fixture = InstalledFixture::new();
        let root = &fixture.context.resource_root;
        let release = crate::manifest::PortableRelease::read(root).unwrap();
        fast_program::verify_previous_critical_program(&release, root).unwrap();
        let helper = root.join(HELPER_PATH);
        let copy = helper.with_extension("renamed");
        let held = fast_program::bind_member(&release, root, HELPER_PATH).unwrap();
        assert!(std::fs::OpenOptions::new().write(true).open(&helper).is_err());
        assert!(std::fs::rename(&helper, &copy).is_err());
        drop(held);
        std::fs::rename(&helper, &copy).unwrap();
        std::fs::rename(&copy, &helper).unwrap();

        let outside = root.join("unsealed-extra.txt");
        std::fs::write(&outside, b"not a startup member").unwrap();
        assert_eq!(fast_program::verify_previous_critical_program(&release, root).unwrap_err(), "maintenance.program_tree_not_exact");
        std::fs::remove_file(outside).unwrap();
        let mut tampered = std::fs::read(&helper).unwrap();
        tampered[0] ^= 1;
        std::fs::write(&helper, &tampered).unwrap();
        assert!(fast_program::verify_member(&release, root, HELPER_PATH).unwrap_err().starts_with("maintenance.program_file_changed:"));
    }

    #[test]
    fn exact_installed_release_is_current_without_preparing_an_update() {
        let fixture = InstalledFixture::new();
        assert_eq!(package::admit_source(&fixture.context, &fixture.note).unwrap_err(), "maintenance.update.higher_version_required");
        assert!(is_current_release(&fixture.context, &fixture.note).unwrap());
        let discovery = select_upgrade::<SignedDelta>(&fixture.context, signed_note(fixture.note.clone()),
            |_, _| panic!("current release needs no history"), |_| panic!("no target lookup"),
            |_| panic!("current release needs no payload metadata"));
        let status = checked_upgrade(&fixture.context, discovery).unwrap();
        assert_eq!(serde_json::to_value(status).unwrap(), serde_json::json!({"status":"current","version":"0.1.4"}));
        assert!(!fixture.context.state_root.exists());
        assert!(!fixture.context.data_root.exists());
        let mut other = fixture.note.clone();
        other.build_id = "b".repeat(64);
        assert!(!is_current_release(&fixture.context, &other).unwrap());
        let discovery = select_upgrade::<SignedDelta>(&fixture.context, signed_note(other),
            |_, _| panic!("do not search for another build at the same version"), |_| panic!("no target lookup"),
            |_| panic!("same version cannot be an upgrade"));
        assert_eq!(checked_upgrade(&fixture.context, discovery).err().as_deref(), Some("maintenance.update.higher_version_required"));
    }

    #[test]
    fn signed_older_latest_is_no_signed_successor_not_current() {
        let fixture = InstalledFixture::at(LOCAL_SETUP_VERSION);
        let (config, response) = release_fixture();
        let latest = latest_for_check(&config, &ReleaseAccess::Public, &fixture.context.version, response, fixture_metadata)
            .unwrap().unwrap();
        let discovery = select_upgrade::<SignedDelta>(&fixture.context, latest,
            |_, _| panic!("do not search behind an older latest release"), |_| panic!("no target lookup"),
            |_| panic!("older release cannot request delta metadata"));
        assert_eq!(discovery.as_ref().err().map(String::as_str), Some(NO_SIGNED_SUCCESSOR));
        let status = checked_upgrade(&fixture.context, discovery).unwrap();
        assert_eq!(serde_json::to_value(status).unwrap(), serde_json::json!({"status":"no_signed_successor","version":LOCAL_SETUP_VERSION}));
        assert!(!fixture.context.state_root.exists());
        assert!(!fixture.context.data_root.exists());
    }

    #[test]
    fn current_release_binds_the_signed_note_but_allows_damaged_local_program_bytes() {
        let fixture = InstalledFixture::new();
        for field in ["version", "manifest", "lock"] {
            let mut note = fixture.note.clone();
            match field {
                "version" => note.version = "0.1.5".into(),
                "manifest" => note.manifest_sha256 = "b".repeat(64),
                _ => note.dependency_lock_sha256 = "c".repeat(64),
            }
            assert_eq!(is_current_release(&fixture.context, &note).unwrap_err(),
                "maintenance.update.current_release_binding_mismatch", "{field}");
        }
        std::fs::write(fixture.context.resource_root.join(crate::managed::deps::LOCK_FILE), b"tampered lock").unwrap();
        assert!(is_current_release(&fixture.context, &fixture.note).unwrap());
    }

    #[test]
    fn current_release_rejects_stale_caller_context() {
        let mut fixture = InstalledFixture::new();
        fixture.context.build_id = "f".repeat(64);
        assert_eq!(is_current_release(&fixture.context, &fixture.note).unwrap_err(), "maintenance.managed.active_build_changed");
    }

    #[test]
    fn online_current_check_follows_signature_before_admission_or_payload_io() {
        let source = include_str!("github.rs");
        let reviewed = source.split("fn prepare_reviewed_latest(").nth(1).unwrap().split("fn reviewed_release(").next().unwrap();
        let reviewed_steps = ["reviewed_release(", "repository.signed_version(", "SignedDelta::read(",
            "require_offer(", "prepare_online("];
        let reviewed_positions = reviewed_steps.map(|step| reviewed.find(step).expect(step));
        assert!(reviewed_positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!reviewed.contains("/latest"));
        let production = source.split("fn prepare_online(").nth(1).unwrap().split("struct SignedDelta").next().unwrap();
        let steps = ["Lease::acquire(", "BoundPreparation::bind(", "delta_acquire::acquire(", "preparation.prepare("];
        let positions = steps.map(|step| production.find(step).expect(step));
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!production.contains("TransferClient"));
    }

    #[test]
    fn reviewed_offer_cannot_follow_a_changed_signed_target() {
        let fixture = InstalledFixture::new();
        let approved = route_note(&fixture.note, "0.3.0", 'b', &[&fixture.context.build_id]);
        let expected_build = approved.note.build_id.clone();
        let read = |version: &Version| exact_tag_release(version, |path| {
            assert_eq!(path, "/tags/v0.3.0");
            Ok(approved)
        });
        assert!(reviewed_release(&fixture.context, "0.3.0", &expected_build, read).is_ok());
        let changed = route_note(&fixture.note, "0.3.0", 'c', &[&fixture.context.build_id]);
        assert_eq!(reviewed_release(&fixture.context, "0.3.0", &expected_build, |_| Ok(changed)).err().unwrap(),
            "maintenance.update.offer_changed");
        assert_eq!(reviewed_release(&fixture.context, "0.3.0-rc.1", &expected_build,
            |_| panic!("prerelease is not the approved stable tag")).err().unwrap(), "maintenance.update.offer_changed");
        assert!(!fixture.context.state_root.exists());
    }

    #[test]
    fn formal_baseline_is_current_and_repairable_but_not_an_inbound_update() {
        let fixture = InstalledFixture::at("0.2.0");
        assert!(is_current_release(&fixture.context, &fixture.note).unwrap());
        let predecessor = InstalledFixture::at("0.1.9");
        assert!(!direct_edge(&predecessor.context, &fixture.note).unwrap(), "the published note declares no inbound source");

        std::fs::write(fixture.context.resource_root.join(crate::managed::deps::LOCK_FILE), b"damaged").unwrap();
        require_repair_target(&fixture.context, &fixture.note).unwrap();
        assert!(require_repair_target(&predecessor.context, &fixture.note).is_err());
        assert!(!fixture.context.state_root.exists() && !predecessor.context.state_root.exists());
    }

    #[test]
    fn future_upgrade_willingness_comes_from_the_signed_sources() {
        let baseline = InstalledFixture::at("0.2.0");
        let predecessor = InstalledFixture::at("0.1.9");
        let mut note = route_note(&baseline.note, "12.0.0", 'b', &[&baseline.context.build_id]).note;
        assert!(direct_edge(&baseline.context, &note).unwrap());
        assert!(!direct_edge(&predecessor.context, &note).unwrap());
        note.supported_sources.push(predecessor.context.build_id.clone());
        assert!(direct_edge(&predecessor.context, &note).unwrap(), "no built-in 0.2.0 minimum");
    }

    fn signed_note(note: package::ReleaseNote) -> SignedRelease {
        use sha2::{Digest, Sha256};
        let note_sha256 = Sha256::digest(serde_json::to_vec(&note).unwrap()).into();
        let assets = [delta_plan::INDEX_NAME, delta_plan::SIGNATURE_NAME, delta_plan::MANIFEST_NAME]
            .into_iter().enumerate().map(|(index, name)| (name.to_owned(), Asset {
                id: index as u64 + 1, name: name.to_owned(), size: 1, state: "uploaded".into(), digest: None,
            })).collect();
        SignedRelease { note, note_sha256, assets }
    }

    fn route_note(template: &package::ReleaseNote, version: &str, build: char, sources: &[&str]) -> SignedRelease {
        let mut note = template.clone();
        note.version = version.into();
        note.build_id = build.to_string().repeat(64);
        note.manifest_sha256 = build.to_string().repeat(64);
        note.supported_sources = sources.iter().map(|source| (*source).into()).collect();
        signed_note(note)
    }

    fn decide(context: &ManagedContext, latest: SignedRelease, history: Vec<SignedRelease>,
        inspect: impl FnMut(&SignedRelease) -> MaintenanceResult<LocalSupport<()>>)
        -> MaintenanceResult<Option<(SignedRelease, ())>> {
        let mut history = history.into_iter().map(|release| (Version::parse(&release.note.version).unwrap(), release))
            .collect::<BTreeMap<_, _>>();
        let versions = history.keys().rev().cloned().collect();
        select_upgrade(context, latest, |_, _| Ok(versions), |version| Ok(history.remove(version).unwrap()), inspect)
    }

    #[test]
    fn direct_latest_across_version_families_does_not_query_history() {
        let installed = InstalledFixture::at("0.2.0");
        let latest = route_note(&installed.note, "2.10.0", 'b', &[&installed.context.build_id]);
        let (offer, ()) = select_upgrade(&installed.context, latest, |_, _| panic!("direct offer needs no history"),
            |_| panic!("direct offer needs no historical tag"), |_| Ok(LocalSupport::Admitted(()))).unwrap().unwrap();
        assert_eq!(offer.note.version, "2.10.0");
    }

    #[test]
    fn each_installation_selects_its_own_signed_next_hop() {
        let installed = InstalledFixture::at("0.2.0");
        let bridge = InstalledFixture::at("0.3.0");
        let latest = || route_note(&installed.note, "0.3.1", 'b', &[&bridge.context.build_id]);
        let mut bridging = bridge.note.clone();
        bridging.supported_sources = vec![installed.context.build_id.clone()];
        let mut inspected = Vec::new();
        let (first, ()) = decide(&installed.context, latest(), vec![signed_note(bridging)], |candidate| {
            inspected.push(candidate.note.version.clone());
            Ok(LocalSupport::Admitted(()))
        }).unwrap().unwrap();
        assert_eq!(first.note.version, "0.3.0");
        assert_eq!(inspected, ["0.3.0"]);
        let (second, ()) = select_upgrade(&bridge.context, latest(), |_, _| panic!("bridge has a direct offer"),
            |_| panic!("bridge has a direct offer"), |_| Ok(LocalSupport::Admitted(()))).unwrap().unwrap();
        assert_eq!(second.note.version, "0.3.1");
    }

    #[test]
    fn internal_022_selects_the_exact_023_delta_and_rechecks_the_confirmed_offer() {
        let installed = InstalledFixture::at("0.2.2");
        let offer = || {
            let mut target = route_note(&installed.note, "0.2.3", 'b', &[&installed.context.build_id]).note;
            target.source_manifest_sha256 = Some(installed.note.manifest_sha256.clone());
            signed_note(target)
        };
        let (selected, ()) = select_upgrade(&installed.context, offer(), |_, _| panic!("direct 0.2.3 edge"),
            |_| panic!("no historical dependency"), |_| Ok(LocalSupport::Admitted(()))).unwrap().unwrap();
        let build = selected.note.build_id.clone();
        let confirmed = reviewed_release(&installed.context, "0.2.3", &build, |tag| {
            assert_eq!(tag.to_string(), "0.2.3");
            Ok(offer())
        }).unwrap();
        assert_eq!(confirmed.offer_id(b"fixture-index"), selected.offer_id(b"fixture-index"));
        assert_ne!(confirmed.offer_id(b"changed-index"), selected.offer_id(b"fixture-index"));

        let mut wrong = offer().note;
        wrong.source_manifest_sha256 = Some("e".repeat(64));
        assert_eq!(select_upgrade(&installed.context, signed_note(wrong.clone()), |_, _| Ok(vec![]),
            |_| panic!("no historical tags"), |_| -> MaintenanceResult<LocalSupport<()>> {
                panic!("no index or program download for an unapproved source manifest")
            }).err().unwrap(), "maintenance.update.source_not_supported");
        assert_eq!(reviewed_release(&installed.context, "0.2.3", &build, |_| Ok(signed_note(wrong)))
            .err().unwrap(), "maintenance.update.source_not_supported");
        assert!(!installed.context.state_root.exists());
    }

    #[test]
    fn bridge_to_highest_destination_beats_newer_dead_end() {
        let installed = InstalledFixture::at("0.2.0");
        let bridge = route_note(&installed.note, "0.3.0", 'b', &[&installed.context.build_id]);
        let dead_end = route_note(&installed.note, "0.3.1", 'c', &[&installed.context.build_id]);
        let latest = route_note(&installed.note, "0.3.2", 'd', &[&bridge.note.build_id]);
        let (selected, ()) = decide(&installed.context, latest, vec![bridge, dead_end], |candidate| {
            assert_eq!(candidate.note.version, "0.3.0", "do not fetch dead-end delta metadata");
            Ok(LocalSupport::Admitted(()))
        }).unwrap().unwrap();
        assert_eq!(selected.note.version, "0.3.0");
    }

    #[test]
    fn backward_lookup_conveys_multiple_hops_and_checks_exact_source_manifest() {
        let installed = InstalledFixture::at("0.2.0");
        let first = route_note(&installed.note, "0.2.5", 'a', &[&installed.context.build_id]);
        let second = route_note(&installed.note, "0.3.0", 'b', &[&first.note.build_id]);
        let dead_end = route_note(&installed.note, "0.3.1", 'c', &[&installed.context.build_id]);
        // The higher signed note requires the exact lower manifest, not just a matching name/build.
        let mut latest = route_note(&installed.note, "0.3.2", 'd', &[&second.note.build_id]);
        latest.note.source_manifest_sha256 = Some(second.note.manifest_sha256.clone());
        let (selected, ()) = decide(&installed.context, latest, vec![first, second, dead_end], |candidate| {
            assert_eq!(candidate.note.version, "0.2.5");
            Ok(LocalSupport::Admitted(()))
        }).unwrap().unwrap();
        assert_eq!(selected.note.version, "0.2.5");

        let bridge = route_note(&installed.note, "0.3.0", 'b', &[&installed.context.build_id]);
        let other = route_note(&installed.note, "0.3.1", 'c', &[&installed.context.build_id]);
        let mut bound_to_different_manifest = route_note(&installed.note, "0.3.2", 'd', &[&bridge.note.build_id]);
        bound_to_different_manifest.note.source_manifest_sha256 = Some("e".repeat(64));
        let (selected, ()) = decide(&installed.context, bound_to_different_manifest, vec![bridge, other],
            |_| Ok(LocalSupport::Admitted(()))).unwrap().unwrap();
        assert_eq!(selected.note.version, "0.3.1", "cannot plan a route to 0.3.2 through mismatched manifest");
    }

    #[test]
    fn newest_with_an_incompatible_local_contract_can_still_be_a_future_destination() {
        let installed = InstalledFixture::at("0.2.0");
        let bridge = route_note(&installed.note, "0.3.0", 'b', &[&installed.context.build_id]);
        let latest = route_note(&installed.note, "0.3.1", 'c', &[&installed.context.build_id, &bridge.note.build_id]);
        let mut inspected = Vec::new();
        let (selected, ()) = decide(&installed.context, latest, vec![bridge], |candidate| {
            inspected.push(candidate.note.version.clone());
            if candidate.note.version == "0.3.1" {
                Ok(LocalSupport::Incompatible("maintenance.owner_migration_requires_supported_validator".into()))
            } else {
                Ok(LocalSupport::Admitted(()))
            }
        }).unwrap().unwrap();
        assert_eq!(selected.note.version, "0.3.0");
        assert_eq!(inspected, ["0.3.1", "0.3.0"]);
    }

    #[test]
    fn no_signed_edge_needs_no_delta_and_corrupt_metadata_is_not_compatibility() {
        let installed = InstalledFixture::at("0.2.0");
        let latest = || route_note(&installed.note, "0.3.1", 'c', &[]);
        let unconnected = route_note(&installed.note, "0.3.0", 'b', &[]);
        assert_eq!(decide(&installed.context, latest(), vec![unconnected], |_| panic!("no delta without an edge"))
            .err().unwrap(), "maintenance.update.source_not_supported");
        assert_eq!(select_upgrade::<()>(&installed.context, latest(), |_, _| Ok(vec![Version::new(0, 3, 0)]),
            |_| Err("maintenance.update.signature_invalid".into()), |_| panic!("no delta without a signed note"))
            .err().unwrap(), "maintenance.update.signature_invalid");
        let direct = route_note(&installed.note, "0.3.1", 'c', &[&installed.context.build_id]);
        assert_eq!(select_upgrade::<()>(&installed.context, direct, |_, _| panic!("do not hide tampered delta"),
            |_| panic!("do not fall back after corruption"), |_| Err("maintenance.update.signature_invalid".into()))
            .err().unwrap(), "maintenance.update.signature_invalid");
        for error in ["maintenance.update.signature_invalid", "maintenance.update.delta_not_published",
            "maintenance.package_support_declaration_invalid", "maintenance.managed.active_build_changed"] {
            assert!(!transition_not_supported(error), "{error}");
        }
    }

    #[test]
    fn old_archive_only_release_is_not_a_delta_hop_and_partial_controls_fail_closed() {
        let installed = InstalledFixture::at("0.2.0");
        let entry = route_note(&installed.note, "0.3.0", 'b', &[&installed.context.build_id]);
        let entry_build = entry.note.build_id.clone();
        let mut old_archive = route_note(&installed.note, "0.3.1", 'c', &[&entry_build]);
        old_archive.assets.clear();
        let viable = route_note(&installed.note, "0.3.2", 'd', &[&installed.context.build_id]);
        let latest = route_note(&installed.note, "0.3.3", 'e', &[&old_archive.note.build_id]);
        let (selected, ()) = decide(&installed.context, latest, vec![entry, old_archive, viable], |candidate| {
            assert_eq!(candidate.note.version, "0.3.2", "cannot go via an archive-only bridge");
            Ok(LocalSupport::Admitted(()))
        }).unwrap().unwrap();
        assert_eq!(selected.note.version, "0.3.2");
        let mut latest = route_note(&installed.note, "0.3.3", 'e', &[&installed.context.build_id]);
        latest.assets.clear();
        assert_eq!(decide(&installed.context, latest, vec![], |_| panic!("no indexed assets to fetch"))
            .err().unwrap(), DELTA_NOT_PUBLISHED);
        let mut latest = route_note(&installed.note, "0.3.3", 'e', &[&installed.context.build_id]);
        latest.assets.remove(delta_plan::SIGNATURE_NAME);
        assert_eq!(decide(&installed.context, latest, vec![], |_| panic!("incomplete controls cannot be read"))
            .err().unwrap(), "maintenance.update.delta_metadata_incomplete");
    }

    #[test]
    fn unrelated_archive_release_cannot_supply_the_local_rejection_reason() {
        let installed = InstalledFixture::at("0.2.2");
        let unrelated = || {
            let mut latest = route_note(&installed.note, "0.3.0", 'e', &[&installed.context.build_id]);
            latest.note.source_manifest_sha256 = Some("f".repeat(64));
            latest.assets.clear();
            latest
        };
        assert_eq!(decide(&installed.context, unrelated(), vec![], |_| panic!("not a local edge"))
            .err().unwrap(), "maintenance.update.source_not_supported");
        let local = route_note(&installed.note, "0.2.3", 'd', &[&installed.context.build_id]);
        let reason = "maintenance.owner_migration_requires_supported_validator";
        assert_eq!(decide(&installed.context, unrelated(), vec![local], |candidate| {
            assert_eq!(candidate.note.version, "0.2.3");
            Ok(LocalSupport::Incompatible(reason.into()))
        }).err().unwrap(), reason);
        assert!(!installed.context.state_root.exists() && !installed.context.data_root.exists());
    }

    #[test]
    fn history_uses_pagination_bounds_and_numeric_stable_versions() {
        let row = |tag: &str, draft, prerelease| serde_json::json!({"tag_name":tag,"draft":draft,"prerelease":prerelease});
        let mut first = vec![row("v0.3.0", false, false), row("v0.8.0", false, true),
            row("v0.9.0-rc.1", false, false), row("v1.0.0", true, false), row("v2.0.0", false, false),
            row("v0.1.0", false, false), row("v0.8.0+other", false, false)];
        first.resize_with(RELEASE_PAGE_SIZE, || row("sovits-deps-fixture", false, true));
        let installed = Version::new(0, 2, 0);
        let newest = Version::new(1, 1, 0);
        let mut pages = Vec::new();
        let matching = release_history(&installed, &newest, |page| {
            pages.push(page);
            Ok(match page {
                1 => Value::Array(std::mem::take(&mut first)),
                2 => Value::Array(vec![row("v0.10.0", false, false), row("v1.1.0", false, false)]),
                _ => panic!("continued past final history page"),
            })
        }).unwrap();
        assert_eq!(matching, [Version::new(0, 10, 0), Version::new(0, 3, 0)]);
        assert_eq!(pages, [1, 2]);

        assert_eq!(release_history(&installed, &newest, |_| Ok(Value::Array(
            vec![row("unrelated", false, true); RELEASE_PAGE_SIZE]))).unwrap_err(),
            "maintenance.update.release_history_limit");
        assert_eq!(release_history(&installed, &newest, |_| Ok(Value::Array(
            vec![row("v0.3.0", false, false); 2]))).unwrap_err(), "maintenance.update.release_history_changed");
    }

    #[test]
    fn repair_requires_the_exact_release_but_allows_damaged_members() {
        let fixture = InstalledFixture::new();
        std::fs::write(fixture.context.resource_root.join(crate::managed::deps::LOCK_FILE), b"damaged").unwrap();
        require_repair_target(&fixture.context, &fixture.note).unwrap();
        for changed in ["version", "build", "manifest"] {
            let mut note = fixture.note.clone();
            match changed {
                "version" => note.version = "0.1.5".into(),
                "build" => note.build_id = "b".repeat(64),
                _ => note.manifest_sha256 = "c".repeat(64),
            }
            assert_eq!(require_repair_target(&fixture.context, &note).unwrap_err(),
                "maintenance.repair.exact_installed_release_required", "{changed}");
        }
    }

    #[test]
    fn repair_acquisition_uses_version_tag_and_verifies_before_payload_io() {
        let source = include_str!("github.rs");
        let check = source.split("fn signed_repair(").nth(1).unwrap().split("pub fn check_exact_repair").next().unwrap();
        assert!(check.contains("repository.signed_version(&version, false)"));
        assert!(!check.contains("/releases/latest"));
        assert!(!check.contains("Lease::acquire("));
        assert!(check.find("repository.signed_version(").unwrap() < check.find("require_repair_target(").unwrap());
        let production = source.split("pub(crate) fn run_online_repair(").nth(1).unwrap().split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains("admit_source("));
        let steps = ["signed_repair(", "SignedDelta::read(", "require_offer(", "Lease::acquire(",
            "require_repair_target(", "delta.fetch(", "run_signed_delta(", "ranges.single("];
        let positions = steps.map(|step| production.find(step).expect(step));
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn authorization_entries_share_the_sealed_config_gate() {
        let fixture = InstalledFixture::new();
        let shown = Cell::new(false);
        let legacy = authorize_with_code(&fixture.context, |code| {
            shown.set(true);
            assert!(!code.is_empty());
        });
        let session = authorize_in_session(&fixture.context,
            |_| panic!("no device code without a sealed config"),
            || panic!("no device flow without a sealed config"));
        for result in [legacy, session] {
            assert_eq!(result.unwrap_err(), "maintenance.managed.control_not_sealed");
        }
        assert!(!shown.get());
    }

    #[test]
    fn device_authorization_stops_at_logout_before_poll_or_after_scope_lookup() {
        let stale = || Err("identity.authentication_required".to_owned());
        let deadline = Instant::now() + Duration::from_secs(30);
        assert_eq!(wait_for_poll(deadline, 5, &stale), stale());
        assert_eq!(wait_for_poll(deadline, u64::MAX, &|| Ok(())).unwrap_err(), "maintenance.github.authorization_expired");
        assert_eq!(finish_device_authorization(&stale, || panic!("stale lookup"), || panic!("stale save")), stale());
        let current = std::cell::Cell::new(true);
        let check = || if current.get() { Ok(()) } else { stale() };
        assert_eq!(finish_device_authorization(&check, || { current.set(false); Ok(()) }, || panic!("late save")), stale());
        current.set(true);
        assert!(finish_device_authorization(&check, || Err("scope denied".into()), || panic!("unverified save")).is_err());
        finish_device_authorization(&check, || Ok(()), || { current.set(false); Ok(()) }).unwrap();
        assert!(!current.get());
    }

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
        repos["repositories"][0]["private"] = Value::Bool(false);
        assert!(validate_repositories(&config, &repos).is_ok());
        repos["total_count"] = Value::from(2);
        assert!(validate_repositories(&config, &repos).is_err());
    }

    #[test]
    fn public_access_skips_even_stale_credentials_but_cannot_bypass_exact_repository_admission() {
        let (mut config, _) = release_fixture();
        config.repository_id = Some(12);
        let mut repo = serde_json::json!({"id":12,"full_name":download::GITHUB_REPOSITORY,"private":false});
        let public = release_access(&config, || Ok(repo.clone()), || panic!("public access must not touch credentials"));
        assert!(matches!(public, Ok(ReleaseAccess::Public)));
        for field in ["id", "full_name", "private"] {
            let mut invalid = repo.clone();
            invalid[field] = Value::Null;
            assert_eq!(release_access(&config, || Ok(invalid), || panic!("must not bypass repository identity"))
                .err().unwrap(), "maintenance.github.single_release_repository_required");
        }
        repo["private"] = Value::Bool(true);
        assert!(release_access(&config, || Ok(repo), || panic!("anonymous must see only public repo")).is_err());

        config.app_id = Some(3);
        config.client_id = Some("Iv1.fixture".into());
        let denied = || Err(download::GITHUB_AUTH_REQUIRED.into());
        assert!(matches!(release_access(&config, denied, || Ok("ghu_fixture".into())), Ok(ReleaseAccess::Scoped(_))));
        assert_eq!(release_access(&config, denied, || Err(download::GITHUB_ACCESS_DENIED.into())).err().unwrap(),
            download::GITHUB_AUTH_REQUIRED);
        assert_eq!(release_access(&config, denied, || Err(download::GITHUB_AUTH_REQUIRED.into())).err().unwrap(),
            download::GITHUB_AUTH_REQUIRED);
        for failure in ["maintenance.download.rate_limited_retry_manually", "maintenance.github.api_network_failed", download::REQUEST_TIMEOUT,
            download::RESPONSE_TIMEOUT, "maintenance.download.read_failed", "maintenance.network.proxy_invalid"] {
            assert_eq!(release_access(&config, || Err(failure.into()), || panic!("no auth fallback on transient failures"))
                .err().unwrap(), failure);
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
