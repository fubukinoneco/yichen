use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tauri::Url;

use crate::browser_financial_policy::require_nonfinancial_url;

const SETTINGS_SCHEMA_VERSION: u16 = 1;
const SETTINGS_FILE_NAME: &str = "site-ai-policy.json";
const MAX_SETTINGS_BYTES: usize = 128 * 1024;
const MAX_SITE_POLICIES: usize = 512;
static NEXT_TEMPORARY_FILE: AtomicU64 = AtomicU64::new(1);

pub(crate) const BROWSER_SERVICE_SITE_POLICY_SNAPSHOT_COMMAND: &str =
    "browser.service.site_policy_snapshot";
pub(crate) const BROWSER_SERVICE_SITE_POLICY_SET_COMMAND: &str = "browser.service.site_policy_set";
pub(crate) const BROWSER_SERVICE_SITE_POLICY_DELETE_COMMAND: &str =
    "browser.service.site_policy_delete";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserSitePolicySnapshotRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserSitePolicySetRequest {
    pub(crate) expected_generation: u64,
    pub(crate) origin: String,
    pub(crate) policy: BrowserSitePolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserSitePolicyDeleteRequest {
    pub(crate) expected_generation: u64,
    pub(crate) origin: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BrowserSitePolicyDeleteResult {
    pub(crate) deleted: bool,
    pub(crate) snapshot: BrowserSitePolicySnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BrowserSitePolicy {
    Allowed,
    ObserveOnly,
    UserActionRequired,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserSiteOperation {
    Read,
    Act,
    Capture,
    Recipe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserSiteDecision {
    Allowed,
    UserActionRequired,
    Denied,
    FinancialPolicyDenied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserSitePolicySnapshot {
    pub(crate) schema_version: u16,
    pub(crate) generation: u64,
    pub(crate) policies: BTreeMap<String, BrowserSitePolicy>,
}

impl Default for BrowserSitePolicySnapshot {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            generation: 0,
            policies: BTreeMap::new(),
        }
    }
}

impl BrowserSitePolicySnapshot {
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(crate) fn policies(&self) -> &BTreeMap<String, BrowserSitePolicy> {
        &self.policies
    }

    pub(crate) fn policy_for_url(&self, page_url: &str) -> BrowserSitePolicy {
        if require_nonfinancial_url(page_url).is_err() {
            return BrowserSitePolicy::Denied;
        }
        match canonical_http_origin(page_url) {
            Ok(origin) => self
                .policies
                .get(&origin)
                .copied()
                .unwrap_or(BrowserSitePolicy::Allowed),
            Err(_) => BrowserSitePolicy::Denied,
        }
    }

    pub(crate) fn decision_for_url(
        &self,
        page_url: &str,
        operation: BrowserSiteOperation,
    ) -> BrowserSiteDecision {
        if canonical_http_origin(page_url).is_ok() && require_nonfinancial_url(page_url).is_err() {
            return BrowserSiteDecision::FinancialPolicyDenied;
        }
        match (self.policy_for_url(page_url), operation) {
            (BrowserSitePolicy::Allowed, _) => BrowserSiteDecision::Allowed,
            (
                BrowserSitePolicy::ObserveOnly,
                BrowserSiteOperation::Read | BrowserSiteOperation::Capture,
            ) => BrowserSiteDecision::Allowed,
            (BrowserSitePolicy::ObserveOnly, _) | (BrowserSitePolicy::Denied, _) => {
                BrowserSiteDecision::Denied
            }
            (BrowserSitePolicy::UserActionRequired, _) => BrowserSiteDecision::UserActionRequired,
        }
    }

    fn validate_persisted(&self) -> Result<(), &'static str> {
        if self.schema_version != SETTINGS_SCHEMA_VERSION
            || self.generation == 0
            || self.policies.len() > MAX_SITE_POLICIES
            || self.policies.keys().any(|origin| {
                !canonical_policy_origin(origin)
                    .is_ok_and(|value| value.as_str() == origin.as_str())
            })
        {
            return Err("browser_service.settings_invalid");
        }
        Ok(())
    }
}

pub(crate) struct BrowserSitePolicyStore {
    path: PathBuf,
    state: Mutex<BrowserSitePolicySnapshot>,
}

impl BrowserSitePolicyStore {
    pub(crate) fn open(person_root: &Path) -> Result<Self, &'static str> {
        let root = canonical_plain_directory(person_root)?;
        let directory = root.join("browser-service");
        ensure_plain_directory(&directory)?;
        let directory =
            fs::canonicalize(&directory).map_err(|_| "browser_service.settings_unavailable")?;
        if !directory.starts_with(&root) {
            return Err("browser_service.settings_path_unsafe");
        }
        let path = directory.join(SETTINGS_FILE_NAME);
        let state = read_settings(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    pub(crate) fn snapshot(&self) -> Result<BrowserSitePolicySnapshot, &'static str> {
        self.state
            .lock()
            .map(|state| state.clone())
            .map_err(|_| "browser_service.settings_unavailable")
    }

    pub(crate) fn set_policy(
        &self,
        expected_generation: u64,
        origin: &str,
        policy: BrowserSitePolicy,
    ) -> Result<BrowserSitePolicySnapshot, &'static str> {
        let origin = canonical_policy_origin(origin)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "browser_service.settings_unavailable")?;
        if state.generation != expected_generation {
            return Err("browser_service.settings_generation_conflict");
        }
        let mut next = state.clone();
        next.generation = next
            .generation
            .checked_add(1)
            .ok_or("browser_service.settings_invalid")?;
        next.policies.insert(origin, policy);
        if next.policies.len() > MAX_SITE_POLICIES {
            return Err("browser_service.settings_invalid");
        }
        write_settings(&self.path, &next)?;
        *state = next.clone();
        Ok(next)
    }

    pub(crate) fn delete_policy(
        &self,
        expected_generation: u64,
        origin: &str,
    ) -> Result<(bool, BrowserSitePolicySnapshot), &'static str> {
        let origin = canonical_policy_origin(origin)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "browser_service.settings_unavailable")?;
        if state.generation != expected_generation {
            return Err("browser_service.settings_generation_conflict");
        }
        if !state.policies.contains_key(&origin) {
            return Ok((false, state.clone()));
        }
        let mut next = state.clone();
        next.generation = next
            .generation
            .checked_add(1)
            .ok_or("browser_service.settings_invalid")?;
        next.policies.remove(&origin);
        write_settings(&self.path, &next)?;
        *state = next.clone();
        Ok((true, next))
    }
}

pub(super) fn canonical_http_origin(value: &str) -> Result<String, &'static str> {
    if value.is_empty()
        || value.len() > 8_192
        || !value.is_ascii()
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err("browser_service.origin_invalid");
    }
    let url = value
        .parse::<Url>()
        .map_err(|_| "browser_service.origin_invalid")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("browser_service.origin_invalid");
    }
    Ok(url.origin().ascii_serialization())
}

pub(super) fn canonical_policy_origin(value: &str) -> Result<String, &'static str> {
    let url = value
        .parse::<Url>()
        .map_err(|_| "browser_service.origin_invalid")?;
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err("browser_service.origin_invalid");
    }
    canonical_http_origin(value)
}

fn canonical_plain_directory(path: &Path) -> Result<PathBuf, &'static str> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "browser_service.settings_unavailable")?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("browser_service.settings_path_unsafe");
    }
    fs::canonicalize(path).map_err(|_| "browser_service.settings_unavailable")
}

fn ensure_plain_directory(path: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(()),
        Ok(_) => Err("browser_service.settings_path_unsafe"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| "browser_service.settings_unavailable")
        }
        Err(_) => Err("browser_service.settings_unavailable"),
    }
}

fn read_settings(path: &Path) -> Result<BrowserSitePolicySnapshot, &'static str> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(_) => return Err("browser_service.settings_unavailable"),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_SETTINGS_BYTES as u64
    {
        return Err("browser_service.settings_path_unsafe");
    }
    let bytes = fs::read(path).map_err(|_| "browser_service.settings_unavailable")?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err("browser_service.settings_invalid");
    }
    let value = serde_json::from_slice::<BrowserSitePolicySnapshot>(&bytes)
        .map_err(|_| "browser_service.settings_invalid")?;
    value.validate_persisted()?;
    Ok(value)
}

fn write_settings(path: &Path, value: &BrowserSitePolicySnapshot) -> Result<(), &'static str> {
    let bytes = serde_json::to_vec(value).map_err(|_| "browser_service.settings_invalid")?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err("browser_service.settings_invalid");
    }
    if fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err("browser_service.settings_path_unsafe");
    }
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        NEXT_TEMPORARY_FILE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| "browser_service.settings_unavailable")?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "browser_service.settings_unavailable")?;
        drop(file);
        yichen_webview_native::durable_move(&temporary, path, true)
            .map_err(|_| "browser_service.settings_unavailable")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_allowed_never_overrides_financial_hard_denial() {
        let mut snapshot = BrowserSitePolicySnapshot::default();
        snapshot.policies.insert(
            "https://open.alipay.com".to_owned(),
            BrowserSitePolicy::Allowed,
        );
        snapshot.policies.insert(
            "https://mall.example".to_owned(),
            BrowserSitePolicy::Allowed,
        );
        for operation in [
            BrowserSiteOperation::Read,
            BrowserSiteOperation::Act,
            BrowserSiteOperation::Capture,
            BrowserSiteOperation::Recipe,
        ] {
            for url in [
                "https://open.alipay.com/",
                "https://mall.example/checkout",
                "https://mall.example/#/wallet",
            ] {
                assert_eq!(snapshot.policy_for_url(url), BrowserSitePolicy::Denied);
                assert_eq!(
                    snapshot.decision_for_url(url, operation),
                    BrowserSiteDecision::FinancialPolicyDenied
                );
            }
            assert_eq!(
                snapshot.decision_for_url("https://mall.example/products", operation),
                BrowserSiteDecision::Allowed
            );
        }
    }

    fn fixture_root(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "yichen-browser-settings-{name}-{}-{}",
            std::process::id(),
            NEXT_TEMPORARY_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("fixture root");
        path
    }

    #[test]
    fn default_allows_valid_sites_and_is_caller_neutral() {
        let root = fixture_root("default");
        let store = BrowserSitePolicyStore::open(&root).expect("store");
        let snapshot = store.snapshot().expect("snapshot");
        let caller_a =
            snapshot.decision_for_url("https://example.com/read", BrowserSiteOperation::Read);
        let caller_b =
            snapshot.decision_for_url("https://example.com/read", BrowserSiteOperation::Read);
        assert_eq!(caller_a, BrowserSiteDecision::Allowed);
        assert_eq!(caller_a, caller_b);
        let long_search_url = format!("https://example.com/search?q={}", "a".repeat(4_096));
        assert_eq!(
            snapshot.decision_for_url(&long_search_url, BrowserSiteOperation::Read),
            BrowserSiteDecision::Allowed
        );
        assert_eq!(
            canonical_http_origin(&long_search_url),
            Ok("https://example.com".to_owned())
        );
        for operation in [
            BrowserSiteOperation::Read,
            BrowserSiteOperation::Act,
            BrowserSiteOperation::Capture,
            BrowserSiteOperation::Recipe,
        ] {
            assert_eq!(
                snapshot.decision_for_url("https://example.com/read", operation),
                BrowserSiteDecision::Allowed
            );
            for url in ["file:///C:/private", "https://user:secret@example.com/"] {
                assert_eq!(
                    snapshot.decision_for_url(url, operation),
                    BrowserSiteDecision::Denied
                );
            }
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn explicit_restrictions_override_default_authority_after_reopen() {
        let root = fixture_root("explicit-restrictions");
        let store = BrowserSitePolicyStore::open(&root).expect("store");
        store
            .set_policy(0, "https://denied.example/", BrowserSitePolicy::Denied)
            .expect("deny");
        store
            .set_policy(
                1,
                "https://manual.example/",
                BrowserSitePolicy::UserActionRequired,
            )
            .expect("manual authorization");
        drop(store);
        let reopened = BrowserSitePolicyStore::open(&root).expect("reopen");
        let snapshot = reopened.snapshot().expect("snapshot");
        for operation in [
            BrowserSiteOperation::Read,
            BrowserSiteOperation::Act,
            BrowserSiteOperation::Capture,
            BrowserSiteOperation::Recipe,
        ] {
            assert_eq!(
                snapshot.decision_for_url("https://denied.example/page", operation),
                BrowserSiteDecision::Denied
            );
            assert_eq!(
                snapshot.decision_for_url("https://manual.example/page", operation),
                BrowserSiteDecision::UserActionRequired
            );
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn canonical_origin_persists_and_observe_only_is_read_only() {
        let root = fixture_root("round-trip");
        let store = BrowserSitePolicyStore::open(&root).expect("store");
        store
            .set_policy(
                0,
                "HTTPS://Example.COM:443/",
                BrowserSitePolicy::ObserveOnly,
            )
            .expect("set");
        drop(store);
        let reopened = BrowserSitePolicyStore::open(&root).expect("reopen");
        let snapshot = reopened.snapshot().expect("snapshot");
        assert_eq!(snapshot.generation(), 1);
        assert_eq!(
            snapshot.policies().get("https://example.com"),
            Some(&BrowserSitePolicy::ObserveOnly)
        );
        assert_eq!(
            snapshot.decision_for_url("https://example.com/a", BrowserSiteOperation::Capture),
            BrowserSiteDecision::Allowed
        );
        assert_eq!(
            snapshot.decision_for_url("https://example.com/a", BrowserSiteOperation::Act),
            BrowserSiteDecision::Denied
        );
        assert_eq!(
            snapshot.decision_for_url("https://example.com/a", BrowserSiteOperation::Recipe),
            BrowserSiteDecision::Denied
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn non_origin_and_secret_fields_are_rejected() {
        let root = fixture_root("invalid");
        let store = BrowserSitePolicyStore::open(&root).expect("store");
        assert!(
            store
                .set_policy(0, "https://example.com/private", BrowserSitePolicy::Allowed,)
                .is_err()
        );
        drop(store);
        let directory = root.join("browser-service");
        fs::write(
            directory.join(SETTINGS_FILE_NAME),
            br#"{"schema_version":1,"generation":1,"policies":{},"cookie":"secret","profile_path":"C:/private"}"#,
        )
        .expect("malicious settings");
        assert!(BrowserSitePolicyStore::open(&root).is_err());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn compare_and_swap_prevents_stale_management_writes() {
        let root = fixture_root("cas");
        let store = BrowserSitePolicyStore::open(&root).expect("store");
        let first = store
            .set_policy(0, "https://example.com/", BrowserSitePolicy::Allowed)
            .expect("first write");
        assert_eq!(first.generation(), 1);
        assert_eq!(
            store.set_policy(0, "https://other.example/", BrowserSitePolicy::ObserveOnly,),
            Err("browser_service.settings_generation_conflict")
        );
        let (deleted, next) = store
            .delete_policy(1, "https://example.com/")
            .expect("delete");
        assert!(deleted);
        assert_eq!(next.generation(), 2);
        drop(store);

        let reopened = BrowserSitePolicyStore::open(&root).expect("reopen");
        assert_eq!(reopened.snapshot().expect("snapshot"), next);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn policies_are_persistent_but_never_shared_between_person_roots() {
        let person_a = fixture_root("person-a");
        let person_b = fixture_root("person-b");
        BrowserSitePolicyStore::open(&person_a)
            .expect("person A store")
            .set_policy(0, "https://example.com/", BrowserSitePolicy::Denied)
            .expect("person A policy");

        let person_a_reopened = BrowserSitePolicyStore::open(&person_a).expect("reopen person A");
        let person_b_store = BrowserSitePolicyStore::open(&person_b).expect("person B store");
        assert_eq!(
            person_a_reopened
                .snapshot()
                .expect("person A snapshot")
                .policy_for_url("https://example.com/page"),
            BrowserSitePolicy::Denied
        );
        assert_eq!(
            person_b_store
                .snapshot()
                .expect("person B snapshot")
                .policy_for_url("https://example.com/page"),
            BrowserSitePolicy::Allowed
        );

        fs::remove_dir_all(person_a).expect("cleanup person A");
        fs::remove_dir_all(person_b).expect("cleanup person B");
    }
}
