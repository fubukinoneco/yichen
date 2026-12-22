use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use reqwest::{blocking::{Client, ClientBuilder, RequestBuilder, Response}, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::{MaintenanceResult, manifest::lower_hex, tree};
use super::{ManagedContext, safe_name};

mod stream;
pub(crate) use stream::{TransferClient, transfer_heading};

pub(crate) const GITHUB_REPOSITORY: &str = "fubukinoneco/yichen";
pub(crate) const GITHUB_API_VERSION: &str = "2026-03-10";
pub(crate) const MAX_ASSET: u64 = 2 * 1024 * 1024 * 1024 - 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Download {
    pub name: String,
    pub url: String,
    pub size_bytes: u64,
    pub sha256: String,
}

impl Download {
    pub(crate) fn validate(&self) -> MaintenanceResult<()> {
        validate_identity(&self.name, self.size_bytes, &self.sha256, 32 * 1024 * 1024 * 1024)?;
        dependency_url(&self.url)?;
        Ok(())
    }
}

pub(super) fn validate_identity(name: &str, size: u64, sha256: &str, max: u64) -> MaintenanceResult<()> {
    if !safe_name(name) || size == 0 || size > max || !lower_hex(sha256, 64) {
        return Err("maintenance.download.lock_invalid".into());
    }
    Ok(())
}

pub(crate) fn client() -> MaintenanceResult<Client> {
    client_builder().build().map_err(|_| "maintenance.download.client_failed".into())
}

pub(crate) fn client_builder() -> ClientBuilder {
    Client::builder().https_only(true).redirect(reqwest::redirect::Policy::none()).referer(false)
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(20)).timeout(Duration::from_secs(60))
        .user_agent("YiChen-maintenance/1")
}

pub(crate) fn https_url(value: &str) -> MaintenanceResult<Url> {
    let url = Url::parse(value).map_err(|_| "maintenance.download.url_invalid")?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
        || url.port().is_some_and(|port| port != 443) || url.fragment().is_some() {
        return Err("maintenance.download.url_invalid".into());
    }
    Ok(url)
}

pub(super) fn approved_python_url(url: &Url) -> bool {
    url.host_str() == Some("github.com") && url.path()
        == "/astral-sh/python-build-standalone/releases/download/20241219/cpython-3.10.16%2B20241219-x86_64-pc-windows-msvc-shared-install_only.tar.gz"
}

fn dependency_url(value: &str) -> MaintenanceResult<Url> {
    let url = https_url(value)?;
    if (!matches!(url.host_str(), Some("files.pythonhosted.org" | "download.pytorch.org" | "www.python.org")) && !approved_python_url(&url))
        || url.query().is_some() {
        return Err("maintenance.download.source_not_admitted".into());
    }
    Ok(url)
}

fn dependency_sources(value: &str) -> MaintenanceResult<Vec<Url>> {
    let official = dependency_url(value)?;
    let mut sources = vec![official.clone()];
    let path = official.path();
    // Mirrors change transport only. The publisher's exact length and digest remain mandatory.
    let mirrors = match official.host_str() {
        Some("files.pythonhosted.org") if path.starts_with("/packages/") => vec![
            format!("https://pypi.tuna.tsinghua.edu.cn{path}"),
            format!("https://mirrors.bfsu.edu.cn/pypi/web{path}"),
        ],
        Some("download.pytorch.org") if path.starts_with("/whl/") => vec![
            format!("https://mirrors.aliyun.com/pytorch-wheels/{}", &path[5..]),
            format!("https://mirror.sjtu.edu.cn/pytorch-wheels/{}", &path[5..]),
        ],
        Some("github.com") => vec![format!("https://registry.npmmirror.com/-/binary/python-build-standalone/{}",
            path.strip_prefix("/astral-sh/python-build-standalone/releases/download/").ok_or("maintenance.download.source_not_admitted")?)],
        _ => Vec::new(),
    };
    for mirror in mirrors { sources.push(https_url(&mirror)?); }
    Ok(sources)
}

fn dependency_redirect(source: &Url, value: &str) -> MaintenanceResult<Url> {
    let target = https_url(value)?;
    let expected = match source.host_str() {
        Some("github.com") if dependency_url(source.as_str()).is_ok() => {
            if matches!(target.host_str(), Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")) {
                return Ok(target);
            }
            return Err("maintenance.download.redirect_not_admitted".into());
        }
        Some("mirror.sjtu.edu.cn") => format!("https://s3.jcloud.sjtu.edu.cn/899a892efef34b1b944a19981040f55b-oss01{}", source.path()),
        Some("registry.npmmirror.com") => format!("https://cdn.npmmirror.com/binaries/{}",
            source.path().strip_prefix("/-/binary/").ok_or("maintenance.download.redirect_not_admitted")?),
        _ => return Err("maintenance.download.redirect_not_admitted".into()),
    };
    if target.as_str() != expected { return Err("maintenance.download.redirect_not_admitted".into()); }
    Ok(target)
}

fn dependency_status(status: u16) -> MaintenanceResult<()> {
    match status {
        200 => Ok(()),
        403 | 404 | 408 | 429 | 500..=599 => Err("maintenance.download.source_unavailable".into()),
        _ => Err("maintenance.download.http_failed".into()),
    }
}

fn may_try_next_source(error: &str) -> bool {
    matches!(error, "maintenance.download.network_failed" | "maintenance.download.connection_timeout"
        | "maintenance.download.source_unavailable" | "maintenance.download.interrupted" | stream::STALLED)
}

fn ordered_sources<T>(sources: &[Url], mut attempt: impl FnMut(&Url, Option<&Url>) -> MaintenanceResult<T>) -> MaintenanceResult<T> {
    for (index, source) in sources.iter().enumerate() {
        match attempt(source, sources.get(index + 1)) {
            Ok(result) => return Ok(result),
            Err(error) if may_try_next_source(&error) => {},
            Err(error) => return Err(error),
        }
    }
    Err("maintenance.download.all_sources_unavailable".into())
}

fn asset_url(asset_id: u64) -> MaintenanceResult<Url> {
    if asset_id == 0 { return Err("maintenance.update.asset_invalid".into()); }
    https_url(&format!("https://api.github.com/repos/{GITHUB_REPOSITORY}/releases/assets/{asset_id}"))
}

#[derive(Clone, Copy)]
pub(crate) enum GitHubAsset<'a> {
    Scoped { id: u64, token: &'a str },
    Public { version: &'a str, name: &'a str },
}

impl GitHubAsset<'_> {
    fn request(self, client: &Client) -> MaintenanceResult<RequestBuilder> {
        match self {
            Self::Scoped { id, token } => Ok(client.get(asset_url(id)?).headers(asset_headers(token)?)),
            // Canonical browser-download URL avoids one REST quota charge per span.
            // Never request a URL supplied by the release JSON.
            Self::Public { version, name } => {
                if semver::Version::parse(version).is_err() || !safe_name(name) {
                    return Err("maintenance.update.asset_invalid".into());
                }
                let url = https_url(&format!("https://github.com/{GITHUB_REPOSITORY}/releases/download/v{version}/{name}"))?;
                Ok(client.get(url))
            }
        }
    }

    fn status(self, response: &Response, redirected: bool) -> MaintenanceResult<()> {
        let status = response.status().as_u16();
        match github_status(status, response.headers()) {
            Err(code) if code == GITHUB_ACCESS_DENIED && redirected => Err("maintenance.download.http_failed".into()),
            Err(code) if code == GITHUB_ACCESS_DENIED && matches!(self, Self::Public { .. }) => {
                Err(GITHUB_AUTH_REQUIRED.into())
            }
            result => result,
        }
    }
}

fn asset_headers(token: &str) -> MaintenanceResult<reqwest::header::HeaderMap> {
    use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
    let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "maintenance.download.network_failed")?;
    bearer.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, bearer);
    headers.insert(ACCEPT, HeaderValue::from_static("application/octet-stream"));
    headers.insert("x-github-api-version", HeaderValue::from_static(GITHUB_API_VERSION));
    Ok(headers)
}

fn redirect_location(headers: &reqwest::header::HeaderMap) -> MaintenanceResult<&str> {
    headers.get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
        .ok_or_else(|| "maintenance.download.redirect_invalid".into())
}

pub(crate) const ASSET_METADATA_TIMEOUT: &str = "maintenance.download.asset_metadata_timeout";
pub(crate) const REQUEST_TIMEOUT: &str = "maintenance.network.request_timeout";
pub(crate) const RESPONSE_TIMEOUT: &str = "maintenance.network.response_timeout";
const ASSET_NETWORK_FAILED: &str = "maintenance.download.network_failed";
const ASSET_TRANSIENT_HTTP: &str = "maintenance.download.transient_http_failure";
pub(crate) const GITHUB_ACCESS_DENIED: &str = "maintenance.github.access_denied_reauthorize";
pub(crate) const GITHUB_AUTH_REQUIRED: &str = "maintenance.github.authorization_required";

pub(crate) fn get_asset(client: &Client, asset: GitHubAsset<'_>, deadline: Option<Instant>) -> MaintenanceResult<Response> {
    let (response, redirected) = request_asset(client, asset, None, |request| {
        // The history traversal shares an absolute deadline. Direct discovery
        // may read a large manifest; bound stalls, not its total transfer rate.
        let request = if let Some(deadline) = deadline {
            let remaining = deadline.checked_duration_since(Instant::now()).filter(|remaining| !remaining.is_zero())
                .ok_or(ASSET_METADATA_TIMEOUT)?;
            request.timeout(remaining)
        } else { request };
        request.send().map_err(|error| {
            request_error(&error, ASSET_NETWORK_FAILED, if deadline.is_some() { ASSET_METADATA_TIMEOUT } else { REQUEST_TIMEOUT }).into()
        })
    })?;
    asset.status(&response, redirected)?;
    Ok(response)
}

fn request_asset(client: &Client, asset: GitHubAsset<'_>, range: Option<&str>,
    mut send: impl FnMut(RequestBuilder) -> MaintenanceResult<Response>) -> MaintenanceResult<(Response, bool)> {
    use reqwest::header::{ACCEPT_ENCODING, RANGE};
    let headers = |request: RequestBuilder| {
        let request = request.header(ACCEPT_ENCODING, "identity");
        if let Some(range) = range { request.header(RANGE, range) } else { request }
    };
    let response = send(headers(asset.request(client)?))?;
    if response.status().as_u16() == 302 {
        // Deliberately a new request with no bearer, API headers, cookies or referer.
        let target = asset_redirect_url(redirect_location(response.headers())?)?;
        drop(response);
        return Ok((send(headers(client.get(target)))?, true));
    }
    Ok((response, false))
}

pub(crate) fn get_asset_range(client: &Client, asset: GitHubAsset<'_>,
    offset: u64, size: u64, asset_size: u64) -> MaintenanceResult<Response> {
    let end = offset.checked_add(size).filter(|end| size != 0 && *end <= asset_size)
        .ok_or("maintenance.update.delta_range_invalid")? - 1;
    let range = format!("bytes={offset}-{end}");
    let (response, redirected) = request_asset(client, asset, Some(&range), |request| {
        request.send().map_err(|error| request_error(&error, ASSET_NETWORK_FAILED, REQUEST_TIMEOUT).into())
    })?;
    if !matches!(response.status().as_u16(), 200 | 206) {
        asset.status(&response, redirected)?;
    }
    require_asset_range(response.status().as_u16(), response.headers(), response.content_length(), offset, end, size, asset_size)?;
    Ok(response)
}

pub(crate) fn retryable_asset_range_error(error: &str) -> bool {
    matches!(error, ASSET_NETWORK_FAILED | ASSET_TRANSIENT_HTTP | REQUEST_TIMEOUT)
}

#[cfg(all(test, windows))]
pub(crate) fn verify_asset_range_fixture(response: Response, offset: u64, size: u64, asset_size: u64)
    -> MaintenanceResult<Response> {
    let end = offset.checked_add(size).filter(|end| size != 0 && *end <= asset_size)
        .ok_or("maintenance.update.delta_range_invalid")? - 1;
    require_asset_range(response.status().as_u16(), response.headers(), response.content_length(), offset, end, size, asset_size)?;
    Ok(response)
}

fn require_asset_range(status: u16, headers: &reqwest::header::HeaderMap, content_length: Option<u64>,
    start: u64, end: u64, size: u64, asset_size: u64) -> MaintenanceResult<()> {
    use reqwest::header::{CONTENT_ENCODING, CONTENT_RANGE};
    let encoded = headers.get_all(CONTENT_ENCODING).iter().any(|value| value.as_bytes() != b"identity");
    if status == 200 {
        // This is not a fallback for a missing slice. Only accept the exact signed
        // whole asset, whose bytes are subsequently checked against the signed inventory.
        if start != 0 || end.checked_add(1) != Some(asset_size) || size != asset_size {
            return Err("maintenance.update.delta_range_not_served".into());
        }
        if encoded || headers.contains_key(CONTENT_RANGE) || content_length != Some(size) {
            return Err("maintenance.update.delta_range_invalid".into());
        }
        return Ok(());
    }
    if status != 206 {
        return Err("maintenance.update.delta_range_invalid".into());
    }
    let expected = format!("bytes {start}-{end}/{asset_size}");
    let mut ranges = headers.get_all(CONTENT_RANGE).iter();
    if ranges.next().and_then(|value| value.to_str().ok()) != Some(expected.as_str()) || ranges.next().is_some()
        || encoded
        || content_length.is_some_and(|length| length != size) {
        return Err("maintenance.update.delta_range_invalid".into());
    }
    Ok(())
}

fn asset_redirect_url(target: &str) -> MaintenanceResult<Url> {
    let url = https_url(target)?;
    if !matches!(url.host_str(), Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")) {
        return Err("maintenance.download.redirect_not_admitted".into());
    }
    Ok(url)
}

pub(crate) fn success(response: Response) -> MaintenanceResult<Response> {
    github_status(response.status().as_u16(), response.headers())?;
    Ok(response)
}

fn github_status(status: u16, headers: &reqwest::header::HeaderMap) -> MaintenanceResult<()> {
    let retry_after = headers.contains_key(reqwest::header::RETRY_AFTER);
    match status {
        200 => Ok(()),
        403 if retry_after || headers.get("x-ratelimit-remaining").is_some_and(|value| value == "0") => {
            Err("maintenance.download.rate_limited_retry_manually".into())
        }
        401 | 403 | 404 => Err(GITHUB_ACCESS_DENIED.into()),
        429 => Err("maintenance.download.rate_limited_retry_manually".into()),
        408 | 500 | 502 | 503 | 504 if !retry_after => Err(ASSET_TRANSIENT_HTTP.into()),
        _ => Err("maintenance.download.http_failed".into()),
    }
}

pub(crate) fn bounded_body(mut response: Response, limit: u64) -> MaintenanceResult<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit) { return Err("maintenance.download.response_too_large".into()); }
    let mut result = Vec::new();
    response.by_ref().take(limit + 1).read_to_end(&mut result)
        .map_err(|error| if body_timed_out(&error) { RESPONSE_TIMEOUT } else { "maintenance.download.read_failed" })?;
    if result.len() as u64 > limit { return Err("maintenance.download.response_too_large".into()); }
    Ok(result)
}

pub(crate) fn request_error(error: &reqwest::Error, network_code: &'static str, timeout_code: &'static str) -> &'static str {
    if error.is_timeout() { timeout_code } else { network_code }
}

pub(crate) fn body_timed_out(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::TimedOut || error.get_ref()
        .and_then(|source| source.downcast_ref::<reqwest::Error>()).is_some_and(reqwest::Error::is_timeout)
}

fn cache_path(context: &ManagedContext, download: &Download) -> MaintenanceResult<PathBuf> {
    let folder = context.directory(&format!("cache/{}", download.sha256))?;
    Ok(folder.join(&download.name))
}

#[cfg(test)]
pub(crate) fn verified_cache(context: &ManagedContext, download: &Download) -> MaintenanceResult<Option<PathBuf>> {
    let path = cache_path(context, download)?;
    if !path.exists() { return Ok(None); }
    verify_file(&path, download.size_bytes, &download.sha256)?;
    Ok(Some(path))
}

pub(crate) fn verify_file(path: &Path, size: u64, hash: &str) -> MaintenanceResult<()> {
    verify_file_observed(path, size, hash, |_| {})
}

pub(crate) fn verify_file_observed(path: &Path, size: u64, hash: &str, observed: impl FnMut(u64)) -> MaintenanceResult<()> {
    tree::safe_file(path)?;
    if fs::metadata(path).map_err(|_| "maintenance.download.file_unreadable")?.len() != size
        || crate::manifest::sha256_file_observed(path, observed)? != hash { return Err("maintenance.download.integrity_failed".into()); }
    Ok(())
}

#[cfg(test)]
pub(crate) fn save_response(context: &ManagedContext, download: &Download, response: impl Read) -> MaintenanceResult<PathBuf> {
    let path = cache_path(context, download)?;
    if path.exists() { verify_file(&path, download.size_bytes, &download.sha256)?; return Ok(path); }
    let mut pending = PendingDownload::create(&path, download)?;
    let mut response = response.take(download.size_bytes + 1);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = response.read(&mut buffer).map_err(|_| "maintenance.download.interrupted")?;
        if count == 0 { break; }
        pending.write(&buffer[..count])?;
    }
    pending.finish()
}

struct PendingDownload<'a> {
    download: &'a Download,
    path: &'a Path,
    partial: PathBuf,
    file: File,
    copied: u64,
}

impl<'a> PendingDownload<'a> {
    fn create(path: &'a Path, download: &'a Download) -> MaintenanceResult<Self> {
        // Failed attempts keep their unique partials; a different source starts a new file.
        static PARTIAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = PARTIAL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tag = format!("{:x}", Sha256::digest(format!("{}:{sequence}", crate::new_session_id())));
        let partial = path.with_file_name(format!("{}.{}.part", download.name, &tag[..12]));
        let file = OpenOptions::new().write(true).create_new(true).open(&partial)
            .map_err(|_| "maintenance.download.cache_unwritable")?;
        Ok(Self { download, path, partial, file, copied: 0 })
    }

    fn write(&mut self, bytes: &[u8]) -> MaintenanceResult<()> {
        if bytes.len() as u64 > self.download.size_bytes - self.copied {
            return Err("maintenance.download.size_mismatch".into());
        }
        self.file.write_all(bytes).map_err(|_| "maintenance.download.cache_unwritable")?;
        self.copied += bytes.len() as u64;
        Ok(())
    }

    fn finish(self) -> MaintenanceResult<PathBuf> {
        let Self { download, path, partial, mut file, copied } = self;
        file.flush().and_then(|_| file.sync_all()).map_err(|_| "maintenance.download.flush_failed")?;
        drop(file);
        if copied < download.size_bytes { return Err("maintenance.download.interrupted".into()); }
        verify_file(&partial, download.size_bytes, &download.sha256)?;
        fs::rename(&partial, path).map_err(|_| "maintenance.download.commit_failed")?;
        Ok(path.to_path_buf())
    }
}

fn obtain(context: &ManagedContext, download: &Download, client: &TransferClient) -> MaintenanceResult<PathBuf> {
    download.validate()?;
    let path = cache_path(context, download)?;
    if stream::reuse_verified(download, &path)? { return Ok(path); }
    ordered_sources(&dependency_sources(&download.url)?, |source, next| client.dependency(download, &path, source, next))
}

const DOWNLOAD_WORKERS: usize = 4;

fn validate_batch(downloads: &[Download]) -> MaintenanceResult<()> {
    let mut names = std::collections::BTreeSet::new();
    for download in downloads {
        download.validate()?;
        if !names.insert(download.name.to_ascii_lowercase()) {
            return Err("maintenance.download.duplicate_artifact_name".into());
        }
    }
    Ok(())
}

fn obtain_in_batches<T: Sync>(
    downloads: &[T],
    operation: impl Fn(&T) -> MaintenanceResult<PathBuf> + Sync,
) -> MaintenanceResult<Vec<PathBuf>> {
    let mut paths = Vec::with_capacity(downloads.len());
    for batch in downloads.chunks(DOWNLOAD_WORKERS) {
        let results = std::thread::scope(|scope| {
            let jobs: Vec<_> = batch.iter().map(|download| {
                let operation = &operation;
                scope.spawn(move || operation(download))
            }).collect();
            // Join every in-flight download before returning an error or releasing the caller's lease.
            jobs.into_iter().map(|job| job.join().unwrap_or_else(|_| {
                Err("maintenance.download.worker_failed".into())
            })).collect::<Vec<_>>()
        });
        for result in results { paths.push(result?); }
    }
    Ok(paths)
}

pub(crate) fn obtain_many(context: &ManagedContext, downloads: &[Download], client: &TransferClient) -> MaintenanceResult<Vec<PathBuf>> {
    validate_batch(downloads)?;
    // Managed directory creation is deliberately serialized; workers only touch distinct artifacts.
    for download in downloads {
        context.directory(&format!("cache/{}", download.sha256))?;
    }
    obtain_in_batches(downloads, |download| obtain(context, download, client))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "one explicit direct network request to a fixed public wheel"]
    fn official_wheel_reaches_product_cache_without_proxy() {
        use crate::managed::deps::tests::Fixture;
        use std::time::Instant;

        let fixture = Fixture::new();
        let wheel = Download {
            name: "aiohappyeyeballs-2.7.1-py3-none-any.whl".into(),
            url: "https://files.pythonhosted.org/packages/71/43/1947f06babed6b3f1d7f38b0c767f52df66bfb2bc10b468c4a7de9eceff2/aiohappyeyeballs-2.7.1-py3-none-any.whl".into(),
            size_bytes: 15_038,
            sha256: "9243213661e29250eb41368e5daa826fc017156c3b8a11440826b2e3ed376472".into(),
        };
        let cache = fixture.context.state_root.join("cache");
        assert!(!cache.exists());
        assert!(verified_cache(&fixture.context, &wheel).unwrap().is_none());
        let mut builder = TransferClient::builder().no_proxy().connect_timeout(Duration::from_secs(8));
        // Prove the official path without downloading any mirror again.
        for alternate in dependency_sources(&wheel.url).unwrap().iter().skip(1) {
            builder = builder.resolve_to_addrs(alternate.host_str().unwrap(), &[]);
        }
        let client = TransferClient::with_builder(builder, Duration::from_secs(8)).unwrap();
        let started = Instant::now();
        let saved = obtain(&fixture.context, &wheel, &client);
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let saved = saved.unwrap_or_else(|code| {
            println!("PRODUCT_DIRECT_RECEIPT={}", serde_json::json!({
                "status": "failed", "origin": "files.pythonhosted.org", "proxy_disabled": true,
                "mirror_network_disabled": true, "cache_empty_before": true, "code": code, "elapsed_ms": elapsed_ms,
            }));
            panic!("official direct product download failed: {code}");
        });
        let cache_folder = cache.join(&wheel.sha256);
        assert_eq!(saved, cache_folder.join(&wheel.name));
        assert_eq!(fs::metadata(&saved).unwrap().len(), wheel.size_bytes);
        assert_eq!(fs::read_dir(cache_folder).unwrap().count(), 1);
        println!("PRODUCT_DIRECT_RECEIPT={}", serde_json::json!({
            "status": "verified", "origin": "files.pythonhosted.org", "url": wheel.url,
            "proxy_disabled": true, "mirror_network_disabled": true, "cache_empty_before": true,
            "product_size_and_digest_checked": true, "size_bytes": wheel.size_bytes, "sha256": wheel.sha256,
            "cache_member": format!("cache/{}/{}", wheel.sha256, wheel.name), "elapsed_ms": elapsed_ms,
        }));
    }

    #[test]
    fn dependency_mirrors_follow_official_source_without_changing_artifact_path() {
        let sources = dependency_sources("https://files.pythonhosted.org/packages/aa/example.whl").unwrap();
        assert_eq!(sources.iter().map(Url::as_str).collect::<Vec<_>>(), vec![
            "https://files.pythonhosted.org/packages/aa/example.whl",
            "https://pypi.tuna.tsinghua.edu.cn/packages/aa/example.whl",
            "https://mirrors.bfsu.edu.cn/pypi/web/packages/aa/example.whl",
        ]);
        let sources = dependency_sources("https://download.pytorch.org/whl/cu128/torch-2.10.0%2Bcu128.whl").unwrap();
        assert_eq!(sources[1].as_str(), "https://mirrors.aliyun.com/pytorch-wheels/cu128/torch-2.10.0%2Bcu128.whl");
        assert_eq!(sources[2].as_str(), "https://mirror.sjtu.edu.cn/pytorch-wheels/cu128/torch-2.10.0%2Bcu128.whl");
        assert!(dependency_sources("https://pypi.tuna.tsinghua.edu.cn/packages/aa/example.whl").is_err());
        assert!(dependency_sources("https://github.com/other/repo/releases/download/v1/python.tar.gz").is_err());
        assert!(dependency_sources("https://github.com/fubukinoneco/yichen/releases/download/v1/example.whl").is_err());
        assert!(dependency_sources(asset_url(42).unwrap().as_str()).is_err());
    }

    #[test]
    fn dependency_fallback_is_ordered_and_never_hides_integrity_or_disk_errors() {
        let sources = dependency_sources("https://files.pythonhosted.org/packages/aa/example.whl").unwrap();
        let mut visited = Vec::new();
        let result = ordered_sources(&sources, |source, next| {
            visited.push(source.clone());
            assert_eq!(next, sources.get(visited.len()));
            match visited.len() {
                1 => Err(stream::STALLED.into()),
                2 => Err("maintenance.download.network_failed".into()),
                _ => Ok(42),
            }
        }).unwrap();
        assert_eq!(result, 42);
        assert_eq!(visited, sources);
        for error in ["maintenance.download.integrity_failed", "maintenance.download.size_mismatch",
            "maintenance.download.cache_unwritable", "maintenance.download.redirect_not_admitted"] {
            let mut calls = 0;
            let result: MaintenanceResult<()> = ordered_sources(&sources, |_, _| { calls += 1; Err(error.into()) });
            assert_eq!(result.unwrap_err(), error);
            assert_eq!(calls, 1);
        }
        let mut calls = 0;
        assert_eq!(ordered_sources(&sources, |_, _| { calls += 1; Ok(()) }).unwrap(), ());
        assert_eq!(calls, 1);
        let unavailable: MaintenanceResult<()> = ordered_sources(&sources, |_, _| Err("maintenance.download.source_unavailable".into()));
        assert_eq!(unavailable.unwrap_err(), "maintenance.download.all_sources_unavailable");
    }

    #[test]
    fn mirror_redirects_are_bound_to_the_same_exact_artifact() {
        let source = Url::parse("https://mirror.sjtu.edu.cn/pytorch-wheels/cu128/audio.whl").unwrap();
        let target = "https://s3.jcloud.sjtu.edu.cn/899a892efef34b1b944a19981040f55b-oss01/pytorch-wheels/cu128/audio.whl";
        assert_eq!(dependency_redirect(&source, target).unwrap().as_str(), target);
        for bad in [target.replace("audio.whl", "other.whl"), format!("{target}?token=secret"),
            target.replace("https:", "http:"), target.replace("s3.jcloud.sjtu.edu.cn", "evil.example")] {
            assert!(dependency_redirect(&source, &bad).is_err());
        }
        let source = Url::parse("https://registry.npmmirror.com/-/binary/python-build-standalone/20241219/python.tar.gz").unwrap();
        assert!(dependency_redirect(&source, "https://cdn.npmmirror.com/binaries/python-build-standalone/20241219/python.tar.gz").is_ok());
        assert!(dependency_redirect(&source, "https://cdn.npmmirror.com/binaries/python-build-standalone/other/python.tar.gz").is_err());
    }

    fn downloads(count: usize) -> Vec<Download> {
        (0..count).map(|index| Download { name: format!("{index}.whl"),
            url: format!("https://files.pythonhosted.org/{index}.whl"),
            size_bytes: 1, sha256: "a".repeat(64) }).collect()
    }

    #[test]
    fn batch_downloads_are_bounded_and_return_input_order() {
        use std::sync::{Barrier, atomic::{AtomicUsize, Ordering}};
        let items = downloads(8);
        let barrier = Barrier::new(DOWNLOAD_WORKERS);
        let active = AtomicUsize::new(0);
        let maximum = AtomicUsize::new(0);
        let paths = obtain_in_batches(&items, |download| {
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            maximum.fetch_max(current, Ordering::SeqCst);
            barrier.wait();
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(PathBuf::from(&download.name))
        }).unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), DOWNLOAD_WORKERS);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(paths, items.iter().map(|item| PathBuf::from(&item.name)).collect::<Vec<_>>());
    }

    #[test]
    fn batch_failure_joins_inflight_work_and_does_not_dispatch_next_batch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let items = downloads(8);
        let completed = AtomicUsize::new(0);
        let result = obtain_in_batches(&items, |download| {
            completed.fetch_add(1, Ordering::SeqCst);
            if download.name == "0.whl" { return Err("synthetic_download_failure".into()); }
            Ok(PathBuf::from(&download.name))
        });
        assert_eq!(result.unwrap_err(), "synthetic_download_failure");
        assert_eq!(completed.load(Ordering::SeqCst), DOWNLOAD_WORKERS);
    }

    #[test]
    fn batch_preflight_rejects_windows_aliases_and_untrusted_sources() {
        let mut items = downloads(2);
        items[0].name = "package.whl".into();
        items[1].name = "PACKAGE.whl".into();
        assert_eq!(validate_batch(&items).unwrap_err(), "maintenance.download.duplicate_artifact_name");
        items[1].name = "other.whl".into();
        items[1].url = "https://untrusted.example/other.whl".into();
        assert!(validate_batch(&items).is_err());
    }

    #[test]
    fn anonymous_vendor_batch_reuses_verified_cache_without_update_configuration() {
        use crate::managed::deps::tests::Fixture;
        let fixture = Fixture::new();
        let artifact = Download { name: "fixture.whl".into(), url: "https://files.pythonhosted.org/fixture.whl".into(),
            size_bytes: 3, sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into() };
        let saved = save_response(&fixture.context, &artifact, &b"abc"[..]).unwrap();
        let client = TransferClient::with_builder(TransferClient::builder().no_proxy()
            .resolve_to_addrs("files.pythonhosted.org", &[]), Duration::from_millis(100)).unwrap();
        let plan = [artifact];
        let obtain = || obtain_many(&fixture.context, &plan, &client);
        assert_eq!(obtain().unwrap(), [saved.clone()]);
        fs::write(saved, b"def").unwrap();
        assert_eq!(obtain().unwrap_err(), "maintenance.download.integrity_failed");
        assert!(!fixture.context.resource_root.join("runtime/maintenance/update.json").exists());
        assert!(!fixture.context.state_root.join("locks/github-auth.lock").exists());
        assert!(!fixture.context.state_root.join("auth-refresh.json").exists());
    }

    #[test]
    fn asset_url_targets_the_exact_windows_release_repository() {
        assert_eq!(asset_url(42).unwrap().as_str(), "https://api.github.com/repos/fubukinoneco/yichen/releases/assets/42");
        assert_eq!(asset_url(0).unwrap_err(), "maintenance.update.asset_invalid");
    }

    #[test]
    fn redirect_builds_an_uncredentialed_request_only_to_exact_asset_hosts() {
        let client = client().unwrap();
        let initial = client.get(asset_url(123).unwrap()).headers(asset_headers("synthetic").unwrap()).build().unwrap();
        assert_eq!(initial.headers()[reqwest::header::AUTHORIZATION], "Bearer synthetic");
        assert!(initial.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
        assert_eq!(initial.headers()[reqwest::header::ACCEPT], "application/octet-stream");
        assert_eq!(initial.headers()["x-github-api-version"], GITHUB_API_VERSION);
        let target = asset_redirect_url("https://release-assets.githubusercontent.com/example?short=secret").unwrap();
        let request = client.get(target).build().unwrap();
        for header in ["authorization", "cookie", "referer", "x-github-api-version"] {
            assert!(!request.headers().contains_key(header));
        }
        for bad in ["http://release-assets.githubusercontent.com/example", "https://api.github.com/repos/evil",
            "https://release-assets.githubusercontent.com.evil.test/file", "https://token@objects.githubusercontent.com/file", "https://objects.githubusercontent.com:8443/file"] {
            assert!(asset_redirect_url(bad).is_err());
        }
    }

    #[test]
    fn public_assets_use_the_canonical_uncredentialed_release_url() {
        let client = client().unwrap();
        let asset = GitHubAsset::Public { version: "0.2.3", name: "delta-001.bin" };
        let request = asset.request(&client).unwrap().build().unwrap();
        assert_eq!(request.url().as_str(), "https://github.com/fubukinoneco/yichen/releases/download/v0.2.3/delta-001.bin");
        for header in ["authorization", "cookie", "referer", "x-github-api-version"] {
            assert!(!request.headers().contains_key(header));
        }
        for (version, name) in [("0.2.3/other", "delta-001.bin"), ("0.2.3", ".."),
            ("0.2.3", "../file"), ("0.2.3", "delta.bin?token=secret")] {
            assert!((GitHubAsset::Public { version, name }).request(&client).is_err());
        }
    }

    #[test]
    fn github_rate_limit_and_denied_ranges_are_not_retried_as_network_errors() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
        let mut headers = HeaderMap::new();
        for status in [401, 403, 404] {
            assert_eq!(github_status(status, &headers).unwrap_err(), GITHUB_ACCESS_DENIED);
        }
        for status in [408, 500, 502, 503, 504] {
            assert!(retryable_asset_range_error(&github_status(status, &headers).unwrap_err()));
        }
        for status in [400, 401, 403, 404, 416, 429] {
            assert!(!retryable_asset_range_error(&github_status(status, &headers).unwrap_err()));
        }
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        assert_eq!(github_status(403, &headers).unwrap_err(), "maintenance.download.rate_limited_retry_manually");
        assert_eq!(github_status(429, &headers).unwrap_err(), "maintenance.download.rate_limited_retry_manually");
        headers.insert(RETRY_AFTER, HeaderValue::from_static("60"));
        assert!(!retryable_asset_range_error(&github_status(503, &headers).unwrap_err()));
    }

    #[test]
    fn delta_range_refuses_full_or_misaddressed_responses() {
        use reqwest::header::{HeaderMap, HeaderValue, CONTENT_ENCODING, CONTENT_RANGE};
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 6-8/18"));
        assert!(require_asset_range(206, &headers, Some(3), 6, 8, 3, 18).is_ok());
        assert_eq!(require_asset_range(200, &headers, Some(18), 6, 8, 3, 18).unwrap_err(),
            "maintenance.update.delta_range_not_served");
        for (offset, end, total, reported) in [(0, 2, 18, 3), (6, 8, 19, 3), (6, 8, 18, 4)] {
            assert!(require_asset_range(206, &headers, Some(reported), offset, end, 3, total).is_err());
        }
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert!(require_asset_range(206, &headers, None, 6, 8, 3, 18).is_err());
        headers.remove(CONTENT_ENCODING);
        headers.append(CONTENT_RANGE, HeaderValue::from_static("bytes 6-8/18"));
        assert!(require_asset_range(206, &headers, Some(3), 6, 8, 3, 18).is_err());
    }

    #[test]
    fn release_request_distinguishes_timeout_before_headers_from_a_stalled_body() {
        use std::{io::{BufRead, BufReader}, net::TcpListener, sync::mpsc, thread};

        for headers_sent in [false, true] {
            let client = client_builder().https_only(false).no_proxy().timeout(Duration::from_secs(1)).build().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let (finished, keep_open) = mpsc::channel::<()>();
            let server = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                let (mut socket, _) = loop {
                    match listener.accept() {
                        Ok(pair) => break pair,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                            thread::sleep(Duration::from_millis(10)),
                        Err(error) => panic!("timeout fixture accept failed: {error}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                socket.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut request = BufReader::new(&socket);
                for _ in 0..16 {
                    let mut line = Vec::new();
                    request.read_until(b'\n', &mut line).unwrap();
                    if line.is_empty() || line == b"\r\n" { break; }
                }
                if headers_sent { socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap(); }
                let _ = keep_open.recv_timeout(Duration::from_secs(3));
            });
            let result = client.get(endpoint).send()
                .map_err(|error| request_error(&error, ASSET_NETWORK_FAILED, REQUEST_TIMEOUT).to_owned())
                .and_then(|response| bounded_body(response, 50));
            drop(finished);
            server.join().unwrap();
            assert_eq!(result.unwrap_err(), if headers_sent { RESPONSE_TIMEOUT } else { REQUEST_TIMEOUT });
        }
    }

    #[test]
    fn internal_delta_whole_member_accepts_exact_200_but_refuses_range_substitution() {
        use reqwest::header::{HeaderMap, HeaderValue, CONTENT_ENCODING, CONTENT_RANGE};
        let mut headers = HeaderMap::new();
        assert!(require_asset_range(200, &headers, Some(18), 0, 17, 18, 18).is_ok());
        for length in [None, Some(17), Some(19)] {
            assert!(require_asset_range(200, &headers, length, 0, 17, 18, 18).is_err());
        }
        assert!(require_asset_range(200, &headers, Some(18), 0, 16, 17, 18).is_err());
        assert!(require_asset_range(200, &headers, Some(18), 1, 17, 17, 18).is_err());
        headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 0-17/18"));
        assert!(require_asset_range(200, &headers, Some(18), 0, 17, 18, 18).is_err());
        assert!(require_asset_range(206, &headers, Some(18), 0, 17, 18, 18).is_ok());
        headers.remove(CONTENT_RANGE);
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert!(require_asset_range(200, &headers, Some(18), 0, 17, 18, 18).is_err());
    }
}
