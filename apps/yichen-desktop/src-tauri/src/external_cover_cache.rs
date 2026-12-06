use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::SystemTime;

use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use reqwest::{StatusCode, Url};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{ExternalIndexV2CoverCacheCleanResult, ExternalIndexV2Entry};

use crate::auth::DesktopIdentityState;
use crate::external_platform::ExternalPlatformServices;
use crate::ipc::random_hex;

pub const COVER_URL_FIELD: &str = "cover_url";

const COVER_DIRECTORY: &str = "external-resource-covers";
const MAX_COVER_BYTES: usize = 5 * 1024 * 1024;
const MAX_COVER_DIMENSION: u32 = 4096;
const MAX_COVER_PIXELS: u64 = 16_000_000;
const MAX_REDIRECTS: usize = 3;
const MAX_BATCH_CONCURRENCY: usize = 4;
const MAX_VALIDATION_CACHE_ENTRIES: usize = 4_096;
const COVER_EXTENSIONS: [&str; 4] = ["png", "jpg", "webp", "gif"];

#[derive(Clone)]
pub struct DesktopExternalCoverCacheState {
    identities_root: PathBuf,
    scope_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    validation_cache: Arc<Mutex<HashMap<String, ValidatedCover>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImageInfo {
    mime_type: &'static str,
    extension: &'static str,
    width: u32,
    height: u32,
}

#[derive(Clone)]
struct ValidatedCover {
    path: PathBuf,
    size_bytes: u64,
    created: SystemTime,
    modified: SystemTime,
    mime_type: &'static str,
}

impl DesktopExternalCoverCacheState {
    pub fn new(identities_root: impl Into<PathBuf>) -> Result<Self, &'static str> {
        let identities_root = identities_root.into();
        if !identities_root.is_absolute() {
            return Err("external_cover.root_invalid");
        }
        fs::create_dir_all(&identities_root).map_err(|_| "external_cover.storage_unavailable")?;
        let identities_root = identities_root
            .canonicalize()
            .map_err(|_| "external_cover.storage_unavailable")?;
        Ok(Self {
            identities_root,
            scope_locks: Arc::new(Mutex::new(HashMap::new())),
            validation_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub async fn lock_scopes(
        &self,
        person_id: &str,
        providers: &[String],
    ) -> Result<Vec<tokio::sync::OwnedMutexGuard<()>>, &'static str> {
        validate_person_id(person_id)?;
        let mut keys = providers
            .iter()
            .map(|provider| {
                validate_provider(provider)?;
                Ok(format!("{person_id}:{provider}"))
            })
            .collect::<Result<Vec<_>, &'static str>>()?;
        keys.sort();
        keys.dedup();
        let locks = {
            let mut registry = self
                .scope_locks
                .lock()
                .map_err(|_| "external_cover.lock_unavailable")?;
            keys.into_iter()
                .map(|key| {
                    registry
                        .entry(key)
                        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                        .clone()
                })
                .collect::<Vec<_>>()
        };
        let mut guards = Vec::with_capacity(locks.len());
        for lock in locks {
            guards.push(lock.lock_owned().await);
        }
        Ok(guards)
    }

    /// Resolves artwork for rows written by one explicit import. The database
    /// revision fence decides whether the downloaded result is still current.
    pub async fn persist_imported_covers(
        &self,
        person_id: &str,
        module_id: &str,
        entries: &[ExternalIndexV2Entry],
    ) -> Vec<(u64, String)> {
        if validate_person_id(person_id).is_err() {
            return Vec::new();
        }

        let mut work: HashMap<(String, String), Vec<u64>> = HashMap::new();
        for entry in entries {
            if entry.module_id != module_id {
                continue;
            }
            let provider = canonical_cover_provider(module_id, entry.remote_provider.as_deref());
            let Some(provider) = provider else {
                continue;
            };
            if !module_provider_allowed(module_id, provider) {
                continue;
            }
            let Some(url) = entry
                .source_fields
                .get(COVER_URL_FIELD)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            work.entry((provider.to_owned(), url.to_owned()))
                .or_default()
                .push(entry.module_resource_id);
        }

        let work = work.into_iter().collect::<Vec<_>>();
        let mut persisted = Vec::new();
        for batch in work.chunks(MAX_BATCH_CONCURRENCY) {
            let mut tasks = Vec::with_capacity(batch.len());
            for ((provider, url), entry_ids) in batch {
                let cache = self.clone();
                let owner = person_id.to_owned();
                let provider = provider.clone();
                let url = url.clone();
                tasks.push((
                    entry_ids.clone(),
                    tauri::async_runtime::spawn(async move {
                        cache.fetch_and_persist(&owner, &provider, &url).await
                    }),
                ));
            }
            for (entry_ids, task) in tasks {
                let Ok(Ok(cover_ref)) = task.await else {
                    continue;
                };
                for entry_id in entry_ids {
                    persisted.push((entry_id, cover_ref.clone()));
                }
            }
        }
        persisted
    }

    async fn fetch_and_persist(
        &self,
        person_id: &str,
        provider: &str,
        source_url: &str,
    ) -> Result<String, &'static str> {
        let bytes = fetch_cover(provider, source_url).await?;
        let image = inspect_image(&bytes)?;
        self.persist_bytes(person_id, provider, &bytes, image)
    }

    fn persist_bytes(
        &self,
        person_id: &str,
        provider: &str,
        bytes: &[u8],
        image: ImageInfo,
    ) -> Result<String, &'static str> {
        validate_image_limits(bytes.len(), image)?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        let cover_ref = format!("{provider}:{digest}");
        let store = self.provider_store(person_id, provider, true)?;
        let target = store.join(format!("{digest}.{}", image.extension));
        if target.exists() {
            let (validated, _) = self.read_cover_path(&target, &digest)?;
            self.remember_validation(person_id, provider, &digest, &target, validated)?;
            return Ok(cover_ref);
        }

        let temporary = store.join(format!(".{digest}.{}.tmp", random_hex(8)?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| "external_cover.storage_unavailable")?;
        let write_result = (|| {
            file.write_all(bytes)
                .map_err(|_| "external_cover.storage_unavailable")?;
            file.sync_all()
                .map_err(|_| "external_cover.storage_unavailable")?;
            fs::rename(&temporary, &target).map_err(|error| {
                if target.is_file() || error.kind() == std::io::ErrorKind::AlreadyExists {
                    "external_cover.concurrent_write"
                } else {
                    "external_cover.storage_unavailable"
                }
            })
        })();
        if let Err(code) = write_result {
            let _ = fs::remove_file(&temporary);
            if code == "external_cover.concurrent_write" {
                let (validated, _) = self.read_cover_path(&target, &digest)?;
                self.remember_validation(person_id, provider, &digest, &target, validated)?;
                return Ok(cover_ref);
            }
            return Err(code);
        }
        let (validated, _) = self.read_cover_path(&target, &digest)?;
        self.remember_validation(person_id, provider, &digest, &target, validated)?;
        Ok(cover_ref)
    }

    pub fn read_cover(
        &self,
        person_id: &str,
        provider: &str,
        digest: &str,
        include_body: bool,
    ) -> Result<(&'static str, u64, Vec<u8>), &'static str> {
        validate_digest(digest)?;
        let store = self.provider_store(person_id, provider, false)?;
        if !store.is_dir() {
            return Err("external_cover.not_found");
        }
        for extension in COVER_EXTENSIONS {
            let path = store.join(format!("{digest}.{extension}"));
            if !path.exists() {
                continue;
            }
            return self.read_cover_for_serve(person_id, provider, digest, &path, include_body);
        }
        Err("external_cover.not_found")
    }

    fn read_cover_path(
        &self,
        path: &Path,
        expected_digest: &str,
    ) -> Result<(ImageInfo, Vec<u8>), &'static str> {
        let metadata = fs::symlink_metadata(path).map_err(|_| "external_cover.not_found")?;
        if !metadata.file_type().is_file()
            || metadata.len() == 0
            || metadata.len() > MAX_COVER_BYTES as u64
        {
            return Err("external_cover.invalid");
        }
        let file = fs::File::open(path).map_err(|_| "external_cover.not_found")?;
        let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
        file.take((MAX_COVER_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "external_cover.invalid")?;
        if bytes.len() > MAX_COVER_BYTES
            || format!("{:x}", Sha256::digest(&bytes)) != expected_digest
        {
            return Err("external_cover.invalid");
        }
        let image = inspect_image(&bytes)?;
        validate_image_limits(bytes.len(), image)?;
        let extension = path.extension().and_then(|value| value.to_str());
        if extension != Some(image.extension) {
            return Err("external_cover.invalid");
        }
        Ok((image, bytes))
    }

    fn read_cover_for_serve(
        &self,
        person_id: &str,
        provider: &str,
        digest: &str,
        path: &Path,
        include_body: bool,
    ) -> Result<(&'static str, u64, Vec<u8>), &'static str> {
        let metadata = fs::symlink_metadata(path).map_err(|_| "external_cover.not_found")?;
        if !metadata.file_type().is_file()
            || metadata.len() == 0
            || metadata.len() > MAX_COVER_BYTES as u64
        {
            return Err("external_cover.invalid");
        }
        let created = metadata.created().map_err(|_| "external_cover.invalid")?;
        let modified = metadata.modified().map_err(|_| "external_cover.invalid")?;
        let key = validation_key(person_id, provider, digest);
        let cached = self
            .validation_cache
            .lock()
            .map_err(|_| "external_cover.lock_unavailable")?
            .get(&key)
            .cloned();
        if let Some(cached) = cached {
            if cached.path == path
                && cached.size_bytes == metadata.len()
                && cached.created == created
                && cached.modified == modified
            {
                if !include_body {
                    return Ok((cached.mime_type, cached.size_bytes, Vec::new()));
                }
                let bytes = read_bounded_file(path, cached.size_bytes)?;
                let after = fs::symlink_metadata(path).map_err(|_| "external_cover.not_found")?;
                if after.len() == cached.size_bytes
                    && after.created().ok() == Some(cached.created)
                    && after.modified().ok() == Some(cached.modified)
                {
                    return Ok((cached.mime_type, cached.size_bytes, bytes));
                }
            }
        }

        let (image, bytes) = self.read_cover_path(path, digest)?;
        self.remember_validation(person_id, provider, digest, path, image)?;
        let size = u64::try_from(bytes.len()).map_err(|_| "external_cover.invalid")?;
        Ok((
            image.mime_type,
            size,
            if include_body { bytes } else { Vec::new() },
        ))
    }

    fn remember_validation(
        &self,
        person_id: &str,
        provider: &str,
        digest: &str,
        path: &Path,
        image: ImageInfo,
    ) -> Result<(), &'static str> {
        let metadata = fs::symlink_metadata(path).map_err(|_| "external_cover.invalid")?;
        let created = metadata.created().map_err(|_| "external_cover.invalid")?;
        let modified = metadata.modified().map_err(|_| "external_cover.invalid")?;
        let key = validation_key(person_id, provider, digest);
        let mut cache = self
            .validation_cache
            .lock()
            .map_err(|_| "external_cover.lock_unavailable")?;
        if cache.len() >= MAX_VALIDATION_CACHE_ENTRIES && !cache.contains_key(&key) {
            if let Some(evicted) = cache.keys().next().cloned() {
                cache.remove(&evicted);
            }
        }
        cache.insert(
            key,
            ValidatedCover {
                path: path.to_owned(),
                size_bytes: metadata.len(),
                created,
                modified,
                mime_type: image.mime_type,
            },
        );
        Ok(())
    }

    pub fn clean_invalid(
        &self,
        person_id: &str,
        provider: &str,
        referenced_cover_refs: &HashSet<String>,
    ) -> Result<ExternalIndexV2CoverCacheCleanResult, &'static str> {
        let scope_prefix = format!("{person_id}:{provider}:");
        self.validation_cache
            .lock()
            .map_err(|_| "external_cover.lock_unavailable")?
            .retain(|key, _| !key.starts_with(&scope_prefix));
        let mut result = ExternalIndexV2CoverCacheCleanResult {
            scanned_count: 0,
            scanned_bytes: 0,
            retained_referenced_count: 0,
            retained_bytes: 0,
            deleted_orphan_count: 0,
            deleted_temporary_count: 0,
            deleted_invalid_count: 0,
            deleted_bytes: 0,
            delete_failed_count: 0,
        };
        let store = self.provider_store(person_id, provider, false)?;
        if !store.is_dir() {
            return Ok(result);
        }
        let referenced_digests = referenced_cover_refs
            .iter()
            .filter_map(|cover_ref| parse_cover_ref(cover_ref).ok())
            .filter_map(|(ref_provider, digest)| {
                (ref_provider == provider).then_some(digest.to_owned())
            })
            .collect::<HashSet<_>>();

        for entry in fs::read_dir(&store).map_err(|_| "external_cover.storage_unavailable")? {
            let entry = entry.map_err(|_| "external_cover.storage_unavailable")?;
            let file_type = entry
                .file_type()
                .map_err(|_| "external_cover.storage_unavailable")?;
            if !file_type.is_file() {
                continue;
            }
            let size_bytes = entry
                .metadata()
                .map_err(|_| "external_cover.storage_unavailable")?
                .len();
            result.scanned_count = result.scanned_count.saturating_add(1);
            result.scanned_bytes = result.scanned_bytes.saturating_add(size_bytes);
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".tmp") {
                record_delete(
                    &path,
                    size_bytes,
                    &mut result.deleted_temporary_count,
                    &mut result.deleted_bytes,
                    &mut result.delete_failed_count,
                );
                continue;
            }
            let Some((digest, extension)) = name.rsplit_once('.') else {
                record_delete(
                    &path,
                    size_bytes,
                    &mut result.deleted_invalid_count,
                    &mut result.deleted_bytes,
                    &mut result.delete_failed_count,
                );
                continue;
            };
            if validate_digest(digest).is_err()
                || !COVER_EXTENSIONS.contains(&extension)
                || self.read_cover_path(&path, digest).is_err()
            {
                record_delete(
                    &path,
                    size_bytes,
                    &mut result.deleted_invalid_count,
                    &mut result.deleted_bytes,
                    &mut result.delete_failed_count,
                );
            } else if referenced_digests.contains(digest) {
                result.retained_referenced_count =
                    result.retained_referenced_count.saturating_add(1);
                result.retained_bytes = result.retained_bytes.saturating_add(size_bytes);
            } else {
                record_delete(
                    &path,
                    size_bytes,
                    &mut result.deleted_orphan_count,
                    &mut result.deleted_bytes,
                    &mut result.delete_failed_count,
                );
            }
        }
        Ok(result)
    }

    fn provider_store(
        &self,
        person_id: &str,
        provider: &str,
        create: bool,
    ) -> Result<PathBuf, &'static str> {
        validate_person_id(person_id)?;
        validate_provider(provider)?;
        let person = self.identities_root.join(person_id);
        if create {
            fs::create_dir_all(&person).map_err(|_| "external_cover.storage_unavailable")?;
        }
        if !person.is_dir() {
            return Ok(person.join(COVER_DIRECTORY).join(provider));
        }
        let person = person
            .canonicalize()
            .map_err(|_| "external_cover.storage_unavailable")?;
        if !person.starts_with(&self.identities_root) {
            return Err("external_cover.path_rejected");
        }
        let cover_root = person.join(COVER_DIRECTORY);
        if create {
            fs::create_dir_all(&cover_root).map_err(|_| "external_cover.storage_unavailable")?;
        }
        if !cover_root.exists() {
            return Ok(cover_root.join(provider));
        }
        let canonical_cover_root = cover_root
            .canonicalize()
            .map_err(|_| "external_cover.storage_unavailable")?;
        if !canonical_cover_root.starts_with(&person) {
            return Err("external_cover.path_rejected");
        }
        let provider_store = canonical_cover_root.join(provider);
        if create {
            fs::create_dir_all(&provider_store)
                .map_err(|_| "external_cover.storage_unavailable")?;
        }
        if !provider_store.exists() {
            return Ok(provider_store);
        }
        let provider_store = provider_store
            .canonicalize()
            .map_err(|_| "external_cover.storage_unavailable")?;
        if !provider_store.starts_with(&canonical_cover_root) {
            return Err("external_cover.path_rejected");
        }
        Ok(provider_store)
    }
}

pub fn external_cover_protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let label = context.webview_label().to_owned();
    let app = context.app_handle().clone();
    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        responder.respond(protocol_response(&label, &app, request));
    }));
}

fn protocol_response(
    webview_label: &str,
    app: &AppHandle,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method, StatusCode as HttpStatus, header};

    if webview_label != "main" {
        return protocol_error(HttpStatus::FORBIDDEN);
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return tauri::http::Response::builder()
            .status(HttpStatus::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(Vec::new())
            .unwrap_or_else(|_| protocol_error(HttpStatus::INTERNAL_SERVER_ERROR));
    }
    let mut segments = request.uri().path().trim_matches('/').split('/');
    let (Some(provider), Some(digest), None) = (segments.next(), segments.next(), segments.next())
    else {
        return protocol_error(HttpStatus::NOT_FOUND);
    };
    if validate_provider(provider).is_err() || validate_digest(digest).is_err() {
        return protocol_error(HttpStatus::NOT_FOUND);
    }
    let identity = app.state::<DesktopIdentityState>();
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        _ => return protocol_error(HttpStatus::UNAUTHORIZED),
    };
    let platform = app.state::<ExternalPlatformServices>();
    let include_body = request.method() == Method::GET;
    let (mime_type, size, bytes) =
        match platform
            .cover_cache()
            .read_cover(&person_id, provider, digest, include_body)
        {
            Ok(value) => value,
            Err(_) => return protocol_error(HttpStatus::NOT_FOUND),
        };
    tauri::http::Response::builder()
        .status(HttpStatus::OK)
        .header(header::CONTENT_TYPE, mime_type)
        .header(header::CONTENT_LENGTH, size.to_string())
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline")
        .body(bytes)
        .unwrap_or_else(|_| protocol_error(HttpStatus::INTERNAL_SERVER_ERROR))
}

fn protocol_error(status: tauri::http::StatusCode) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Vec::new())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

async fn fetch_cover(provider: &str, source_url: &str) -> Result<Vec<u8>, &'static str> {
    let mut url = Url::parse(source_url).map_err(|_| "external_cover.url_rejected")?;
    for redirect_count in 0..=MAX_REDIRECTS {
        let client = pinned_client(provider, &url).await?;
        let mut response = client
            .get(url.clone())
            .header(ACCEPT, "image/webp,image/png,image/jpeg,image/gif")
            .send()
            .await
            .map_err(|_| "external_cover.network_failed")?;
        if response.status().is_redirection() {
            if redirect_count == MAX_REDIRECTS {
                return Err("external_cover.redirect_rejected");
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("external_cover.redirect_rejected")?;
            url = url
                .join(location)
                .map_err(|_| "external_cover.redirect_rejected")?;
            continue;
        }
        if response.status() != StatusCode::OK {
            return Err("external_cover.network_failed");
        }
        if response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|length| length == 0 || length > MAX_COVER_BYTES)
        {
            return Err("external_cover.size_rejected");
        }
        let declared_mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(normalize_image_mime)
            .ok_or("external_cover.mime_rejected")?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "external_cover.network_failed")?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_COVER_BYTES {
                return Err("external_cover.size_rejected");
            }
            bytes.extend_from_slice(&chunk);
        }
        let image = inspect_image(&bytes)?;
        if declared_mime != image.mime_type {
            return Err("external_cover.mime_rejected");
        }
        validate_image_limits(bytes.len(), image)?;
        return Ok(bytes);
    }
    Err("external_cover.redirect_rejected")
}

async fn pinned_client(provider: &str, url: &Url) -> Result<reqwest::Client, &'static str> {
    validate_remote_url(provider, url)?;
    let host = url
        .host_str()
        .ok_or("external_cover.url_rejected")?
        .to_owned();
    let lookup_host = host.clone();
    let addresses = tauri::async_runtime::spawn_blocking(move || {
        (lookup_host.as_str(), 443)
            .to_socket_addrs()
            .map(|addresses| addresses.collect::<Vec<_>>())
    })
    .await
    .map_err(|_| "external_cover.dns_failed")?
    .map_err(|_| "external_cover.dns_failed")?;
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err("external_cover.private_host_rejected");
    }
    let resolved = addresses
        .into_iter()
        .map(|address| SocketAddr::new(address.ip(), 443))
        .collect::<Vec<_>>();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5))
        .resolve_to_addrs(&host, &resolved)
        .build()
        .map_err(|_| "external_cover.client_unavailable")
}

fn validate_remote_url(provider: &str, url: &Url) -> Result<(), &'static str> {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("external_cover.url_rejected");
    }
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or("external_cover.url_rejected")?;
    let allowed = match provider {
        "netease" => domain_matches(&host, "music.126.net"),
        "qq" => host == "y.gtimg.cn" || domain_matches(&host, "qpic.cn"),
        "kugou" => domain_matches(&host, "kugou.com"),
        "bilibili" => domain_matches(&host, "hdslb.com") || domain_matches(&host, "biliimg.com"),
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err("external_cover.host_rejected")
    }
}

fn domain_matches(host: &str, suffix: &str) -> bool {
    host == suffix || host.ends_with(&format!(".{suffix}"))
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_broadcast()
                && !ip.is_documentation()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && octets[0] != 0
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                && !(octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                && octets[0] < 240
        }
        IpAddr::V6(ip) => {
            if let Some(ipv4) = ip.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(ipv4));
            }
            let segments = ip.segments();
            // Accept only global-unicast space and exclude transition or
            // documentation ranges that can encode non-public IPv4 targets.
            (segments[0] & 0xe000) == 0x2000
                && !(segments[0] == 0x2001 && matches!(segments[1], 0x0000 | 0x0002 | 0x0db8))
                && segments[0] != 0x2002
        }
    }
}

fn normalize_image_mime(value: &str) -> Option<&'static str> {
    match value
        .split(';')
        .next()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

fn inspect_image(bytes: &[u8]) -> Result<ImageInfo, &'static str> {
    let image = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        inspect_png(bytes)?
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        inspect_jpeg(bytes)?
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        inspect_gif(bytes)?
    } else if bytes.len() >= 16 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        inspect_webp(bytes)?
    } else {
        return Err("external_cover.magic_rejected");
    };
    validate_image_limits(bytes.len(), image)?;
    Ok(image)
}

fn inspect_png(bytes: &[u8]) -> Result<ImageInfo, &'static str> {
    if bytes.len() < 45 || &bytes[12..16] != b"IHDR" {
        return Err("external_cover.image_invalid");
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap_or([0; 4]));
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap_or([0; 4]));
    let mut offset = 8_usize;
    let mut saw_idat = false;
    let mut saw_iend = false;
    while offset.saturating_add(12) <= bytes.len() {
        let length = u32::from_be_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .map_err(|_| "external_cover.image_invalid")?,
        ) as usize;
        let end = offset
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
            .filter(|value| *value <= bytes.len())
            .ok_or("external_cover.image_invalid")?;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let expected_crc = u32::from_be_bytes(
            bytes[end - 4..end]
                .try_into()
                .map_err(|_| "external_cover.image_invalid")?,
        );
        if png_crc32(&bytes[offset + 4..end - 4]) != expected_crc {
            return Err("external_cover.image_invalid");
        }
        saw_idat |= chunk_type == b"IDAT";
        if chunk_type == b"IEND" {
            saw_iend = length == 0 && end == bytes.len();
            break;
        }
        offset = end;
    }
    if !saw_idat || !saw_iend {
        return Err("external_cover.image_invalid");
    }
    Ok(ImageInfo {
        mime_type: "image/png",
        extension: "png",
        width,
        height,
    })
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn inspect_jpeg(bytes: &[u8]) -> Result<ImageInfo, &'static str> {
    if bytes.len() < 8 || !bytes.ends_with(&[0xff, 0xd9]) {
        return Err("external_cover.image_invalid");
    }
    let mut offset = 2_usize;
    let mut dimensions = None;
    let mut saw_scan = false;
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xff {
            if saw_scan {
                offset += 1;
                continue;
            }
            return Err("external_cover.image_invalid");
        }
        while offset < bytes.len() && bytes[offset] == 0xff {
            offset += 1;
        }
        if offset >= bytes.len() {
            break;
        }
        let marker = bytes[offset];
        offset += 1;
        if marker == 0xd9 {
            break;
        }
        if marker == 0x00 || (0xd0..=0xd7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if offset + 2 > bytes.len() {
            return Err("external_cover.image_invalid");
        }
        let length = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]) as usize;
        if length < 2 || offset + length > bytes.len() {
            return Err("external_cover.image_invalid");
        }
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            if length < 7 {
                return Err("external_cover.image_invalid");
            }
            dimensions = Some((
                u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]) as u32,
                u16::from_be_bytes([bytes[offset + 3], bytes[offset + 4]]) as u32,
            ));
        }
        if marker == 0xda {
            saw_scan = true;
        }
        offset += length;
    }
    let (width, height) = dimensions.ok_or("external_cover.image_invalid")?;
    if !saw_scan {
        return Err("external_cover.image_invalid");
    }
    Ok(ImageInfo {
        mime_type: "image/jpeg",
        extension: "jpg",
        width,
        height,
    })
}

fn inspect_gif(bytes: &[u8]) -> Result<ImageInfo, &'static str> {
    if bytes.len() < 14 || bytes.last() != Some(&0x3b) {
        return Err("external_cover.image_invalid");
    }
    let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    Ok(ImageInfo {
        mime_type: "image/gif",
        extension: "gif",
        width,
        height,
    })
}

fn inspect_webp(bytes: &[u8]) -> Result<ImageInfo, &'static str> {
    if bytes.len() < 30
        || u32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4])) as usize + 8 != bytes.len()
    {
        return Err("external_cover.image_invalid");
    }
    let chunk = &bytes[12..16];
    let (width, height) = match chunk {
        b"VP8X" if bytes.len() >= 30 => (
            1 + read_u24_le(&bytes[24..27]),
            1 + read_u24_le(&bytes[27..30]),
        ),
        b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9d, 0x01, 0x2a] => (
            u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3fff,
            u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3fff,
        ),
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2f => {
            let b0 = bytes[21] as u32;
            let b1 = bytes[22] as u32;
            let b2 = bytes[23] as u32;
            let b3 = bytes[24] as u32;
            (
                1 + b0 + ((b1 & 0x3f) << 8),
                1 + (b1 >> 6) + (b2 << 2) + ((b3 & 0x0f) << 10),
            )
        }
        _ => return Err("external_cover.image_invalid"),
    };
    Ok(ImageInfo {
        mime_type: "image/webp",
        extension: "webp",
        width,
        height,
    })
}

fn read_u24_le(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn validate_image_limits(bytes_len: usize, image: ImageInfo) -> Result<(), &'static str> {
    if bytes_len == 0
        || bytes_len > MAX_COVER_BYTES
        || image.width == 0
        || image.height == 0
        || image.width > MAX_COVER_DIMENSION
        || image.height > MAX_COVER_DIMENSION
        || u64::from(image.width).saturating_mul(u64::from(image.height)) > MAX_COVER_PIXELS
    {
        Err("external_cover.image_limits_rejected")
    } else {
        Ok(())
    }
}

fn module_provider_allowed(module_id: &str, provider: &str) -> bool {
    matches!(
        (module_id, provider),
        ("netmusic_music", "netease" | "qq" | "kugou") | ("bilibili", "bilibili")
    )
}

pub fn validate_clean_scope(module_id: &str, provider: &str) -> Result<(), &'static str> {
    if module_provider_allowed(module_id, provider) {
        Ok(())
    } else {
        Err("external_cover.scope_invalid")
    }
}

pub fn canonical_cover_provider<'a>(module_id: &str, provider: Option<&'a str>) -> Option<&'a str> {
    match (module_id, provider) {
        ("netmusic_music", Some(provider @ ("netease" | "qq" | "kugou"))) => Some(provider),
        ("bilibili", Some("bilibili") | None) => Some("bilibili"),
        _ => None,
    }
}

fn validate_person_id(value: &str) -> Result<(), &'static str> {
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("external_cover.person_invalid")
    }
}

fn validate_provider(value: &str) -> Result<(), &'static str> {
    if matches!(value, "netease" | "qq" | "kugou" | "bilibili") {
        Ok(())
    } else {
        Err("external_cover.provider_invalid")
    }
}

fn validate_digest(value: &str) -> Result<(), &'static str> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err("external_cover.ref_invalid")
    }
}

pub fn parse_cover_ref(value: &str) -> Result<(&str, &str), &'static str> {
    let (provider, digest) = value.split_once(':').ok_or("external_cover.ref_invalid")?;
    validate_provider(provider)?;
    validate_digest(digest)?;
    Ok((provider, digest))
}

fn validation_key(person_id: &str, provider: &str, digest: &str) -> String {
    format!("{person_id}:{provider}:{digest}")
}

fn read_bounded_file(path: &Path, expected_size: u64) -> Result<Vec<u8>, &'static str> {
    if expected_size == 0 || expected_size > MAX_COVER_BYTES as u64 {
        return Err("external_cover.invalid");
    }
    let file = fs::File::open(path).map_err(|_| "external_cover.not_found")?;
    let mut bytes = Vec::with_capacity(usize::try_from(expected_size).unwrap_or(0));
    file.take((MAX_COVER_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "external_cover.invalid")?;
    if bytes.len() as u64 == expected_size {
        Ok(bytes)
    } else {
        Err("external_cover.invalid")
    }
}

fn record_delete(
    path: &Path,
    size_bytes: u64,
    deleted: &mut u64,
    deleted_bytes: &mut u64,
    failed: &mut u64,
) {
    match fs::remove_file(path) {
        Ok(()) => {
            *deleted = deleted.saturating_add(1);
            *deleted_bytes = deleted_bytes.saturating_add(size_bytes);
        }
        Err(_) => *failed = failed.saturating_add(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    struct TestDirectory(PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_directory() -> TestDirectory {
        TestDirectory(std::env::temp_dir().join(format!(
            "yichen-cover-test-{}",
            random_hex(8).expect("random test directory")
        )))
    }

    fn one_pixel_png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
            .expect("valid fixture")
    }

    #[test]
    fn cover_ref_is_provider_scoped_and_path_safe() {
        let digest = "a".repeat(64);
        assert_eq!(
            parse_cover_ref(&format!("netease:{digest}")),
            Ok(("netease", digest.as_str()))
        );
        assert!(parse_cover_ref("netease:../escape").is_err());
        assert!(parse_cover_ref(&format!("unknown:{digest}")).is_err());
    }

    #[test]
    fn provider_cdn_policy_rejects_http_credentials_and_cross_provider_hosts() {
        assert!(
            validate_remote_url(
                "netease",
                &Url::parse("https://p3.music.126.net/a.jpg").expect("url")
            )
            .is_ok()
        );
        assert!(
            validate_remote_url(
                "netease",
                &Url::parse("http://p3.music.126.net/a.jpg").expect("url")
            )
            .is_err()
        );
        assert!(
            validate_remote_url(
                "netease",
                &Url::parse("https://user:secret@p3.music.126.net/a.jpg").expect("url")
            )
            .is_err()
        );
        assert!(
            validate_remote_url(
                "qq",
                &Url::parse("https://p3.music.126.net/a.jpg").expect("url")
            )
            .is_err()
        );
    }

    #[test]
    fn private_and_special_addresses_are_never_fetch_targets() {
        for address in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.1.1",
            "192.0.2.1",
            "224.0.0.1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "2002:7f00:1::",
        ] {
            assert!(!is_public_ip(address.parse().expect("ip")), "{address}");
        }
        assert!(is_public_ip("1.1.1.1".parse().expect("ip")));
    }

    #[test]
    fn png_validation_checks_dimensions_and_chunk_integrity() {
        let bytes = one_pixel_png();
        let image = inspect_image(&bytes).expect("valid png");
        assert_eq!((image.width, image.height), (1, 1));
        let mut corrupt = bytes;
        corrupt[20] ^= 1;
        assert!(inspect_image(&corrupt).is_err());
    }

    #[test]
    fn explicit_clean_keeps_live_cover_and_removes_only_invalid_files() {
        let root = test_directory();
        let state =
            DesktopExternalCoverCacheState::new(root.0.join("identities")).expect("cover state");
        let person_id = "a".repeat(64);
        let bytes = one_pixel_png();
        let image = inspect_image(&bytes).expect("image");
        let cover_ref = state
            .persist_bytes(&person_id, "netease", &bytes, image)
            .expect("persist cover");
        let store = state
            .provider_store(&person_id, "netease", false)
            .expect("provider store");
        fs::write(store.join(".abandoned.tmp"), b"temporary").expect("temporary file");
        fs::write(store.join("not-an-image.jpg"), b"invalid").expect("invalid file");
        let result = state
            .clean_invalid(&person_id, "netease", &HashSet::from([cover_ref.clone()]))
            .expect("clean");
        assert_eq!(result.retained_referenced_count, 1);
        assert_eq!(result.deleted_temporary_count, 1);
        assert_eq!(result.deleted_invalid_count, 1);
        let (_, digest) = parse_cover_ref(&cover_ref).expect("cover ref");
        assert!(
            state
                .read_cover(&person_id, "netease", digest, false)
                .is_ok()
        );
    }
}
