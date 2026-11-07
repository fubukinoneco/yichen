use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use reqwest::{blocking::{Client, Response}, Url};
use serde::{Deserialize, Serialize};
use crate::{MaintenanceResult, manifest::{lower_hex, sha256_file}, tree};
use super::{ManagedContext, safe_name};

pub(crate) const GITHUB_REPOSITORY: &str = "fubukinoneco/yichen";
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

fn validate_identity(name: &str, size: u64, sha256: &str, max: u64) -> MaintenanceResult<()> {
    if !safe_name(name) || size == 0 || size > max || !lower_hex(sha256, 64) {
        return Err("maintenance.download.lock_invalid".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubWheelAsset {
    pub name: String,
    pub github_asset_id: u64,
    pub size_bytes: u64,
    pub sha256: String,
}

impl GithubWheelAsset {
    pub(crate) fn distribution(&self) -> Option<(&'static str, &'static str)> {
        match self.name.as_str() {
            "jieba_fast-0.53-cp310-cp310-win_amd64.whl" => Some(("jieba-fast", "0.53")),
            "jieba-0.42.1-py3-none-any.whl" => Some(("jieba", "0.42.1")),
            "distance-0.1.3-py3-none-any.whl" => Some(("distance", "0.1.3")),
            _ => None,
        }
    }

    fn validate(&self) -> MaintenanceResult<()> {
        validate_identity(&self.name, self.size_bytes, &self.sha256, MAX_ASSET)?;
        if self.github_asset_id == 0 || self.distribution().is_none() {
            return Err("maintenance.download.release_wheel_not_admitted".into());
        }
        Ok(())
    }

    fn cache_descriptor(&self) -> Download {
        // Cache functions bind bytes only. A release asset never enters the anonymous URL downloader.
        Download { name: self.name.clone(), size_bytes: self.size_bytes, sha256: self.sha256.clone(), url: String::new() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependencyArtifact {
    Vendor(Download),
    Github(GithubWheelAsset),
}

impl DependencyArtifact {
    pub(crate) fn validate(&self) -> MaintenanceResult<()> {
        match self { Self::Vendor(file) => file.validate(), Self::Github(file) => file.validate() }
    }
    pub(crate) fn name(&self) -> &str {
        match self { Self::Vendor(file) => &file.name, Self::Github(file) => &file.name }
    }
    pub(crate) fn sha256(&self) -> &str {
        match self { Self::Vendor(file) => &file.sha256, Self::Github(file) => &file.sha256 }
    }
    pub(crate) fn size_bytes(&self) -> u64 {
        match self { Self::Vendor(file) => file.size_bytes, Self::Github(file) => file.size_bytes }
    }
}

pub(crate) fn client() -> MaintenanceResult<Client> {
    Client::builder().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20)).timeout(Duration::from_secs(900))
        .user_agent("YiChen-maintenance/1").build().map_err(|_| "maintenance.download.client_failed".into())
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

fn dependency_response(client: &Client, source: &Url) -> MaintenanceResult<Response> {
    let mut response = client.get(source.clone()).send().map_err(|_| "maintenance.download.network_failed")?;
    if matches!(response.status().as_u16(), 301 | 302 | 307 | 308) {
        let target = response.headers().get(reqwest::header::LOCATION).and_then(|value| value.to_str().ok())
            .ok_or("maintenance.download.redirect_invalid")?;
        response = client.get(dependency_redirect(source, target)?).send().map_err(|_| "maintenance.download.network_failed")?;
    }
    match response.status().as_u16() {
        200 => Ok(response),
        403 | 404 | 408 | 429 | 500..=599 => Err("maintenance.download.source_unavailable".into()),
        _ => Err("maintenance.download.http_failed".into()),
    }
}

fn ordered_sources<T>(sources: &[Url], mut attempt: impl FnMut(&Url) -> MaintenanceResult<T>) -> MaintenanceResult<T> {
    for (index, source) in sources.iter().enumerate() {
        match attempt(source) {
            Ok(result) => return Ok(result),
            Err(error) if matches!(error.as_str(), "maintenance.download.network_failed"
                | "maintenance.download.source_unavailable" | "maintenance.download.interrupted") => {
                eprintln!("Dependency source {}/{} unavailable ({}); {}.", index + 1, sources.len(),
                    source.host_str().unwrap_or("unknown"), if index + 1 < sources.len() { "trying next source" } else { "stopping" });
            }
            Err(error) => return Err(error),
        }
    }
    Err("maintenance.download.all_sources_unavailable".into())
}

fn asset_url(asset_id: u64) -> MaintenanceResult<String> {
    if asset_id == 0 { return Err("maintenance.update.asset_invalid".into()); }
    Ok(format!("https://api.github.com/repos/{GITHUB_REPOSITORY}/releases/assets/{asset_id}"))
}

/// Authorization is constructed only for the first exact API request. No ambient auth or cookies.
pub(crate) fn get_asset(client: &Client, asset_id: u64, token: &str) -> MaintenanceResult<Response> {
    let response = client.get(asset_url(asset_id)?).bearer_auth(token).header("Accept", "application/octet-stream")
        .header("X-GitHub-Api-Version", "2026-03-10").send().map_err(|_| "maintenance.download.network_failed")?;
    if response.status().as_u16() == 302 {
        let target = response.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
            .ok_or("maintenance.download.redirect_invalid")?;
        // Deliberately a new request with no bearer, API headers, cookies or referer.
        return success(redirect_request(client, target)?.send().map_err(|_| "maintenance.download.network_failed")?);
    }
    success(response)
}

fn redirect_request(client: &Client, target: &str) -> MaintenanceResult<reqwest::blocking::RequestBuilder> {
    let url = https_url(target)?;
    if !matches!(url.host_str(), Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")) {
        return Err("maintenance.download.redirect_not_admitted".into());
    }
    Ok(client.get(url))
}

pub(crate) fn success(response: Response) -> MaintenanceResult<Response> {
    match response.status().as_u16() {
        200 => Ok(response),
        401 | 403 | 404 => Err("maintenance.github.access_denied_reauthorize".into()),
        429 => Err("maintenance.download.rate_limited_retry_manually".into()),
        _ => Err("maintenance.download.http_failed".into()),
    }
}

pub(crate) fn bounded_body(mut response: Response, limit: u64) -> MaintenanceResult<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit) { return Err("maintenance.download.response_too_large".into()); }
    let mut result = Vec::new();
    response.by_ref().take(limit + 1).read_to_end(&mut result).map_err(|_| "maintenance.download.read_failed")?;
    if result.len() as u64 > limit { return Err("maintenance.download.response_too_large".into()); }
    Ok(result)
}

pub(crate) fn verified_cache(context: &ManagedContext, download: &Download) -> MaintenanceResult<Option<PathBuf>> {
    let folder = context.directory(&format!("cache/{}", download.sha256))?;
    let path = folder.join(&download.name);
    if !path.exists() { return Ok(None); }
    verify_file(&path, download.size_bytes, &download.sha256)?;
    Ok(Some(path))
}

pub(crate) fn verify_file(path: &Path, size: u64, hash: &str) -> MaintenanceResult<()> {
    tree::safe_file(path)?;
    if fs::metadata(path).map_err(|_| "maintenance.download.file_unreadable")?.len() != size
        || sha256_file(path)? != hash { return Err("maintenance.download.integrity_failed".into()); }
    Ok(())
}

pub(crate) fn save_response(context: &ManagedContext, download: &Download, mut response: impl Read) -> MaintenanceResult<PathBuf> {
    let folder = context.directory(&format!("cache/{}", download.sha256))?;
    let path = folder.join(&download.name);
    if path.exists() { verify_file(&path, download.size_bytes, &download.sha256)?; return Ok(path); }
    // Never overwrite a prior partial or verified download. A failed attempt is explicit and reusable full files survive.
    let partial = folder.join(format!("{}.{}.part", download.name, &crate::new_session_id()[..12]));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&partial).map_err(|_| "maintenance.download.cache_unwritable")?;
    let mut response = response.by_ref().take(download.size_bytes + 1);
    let mut copied = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = response.read(&mut buffer).map_err(|_| "maintenance.download.interrupted")?;
        if count == 0 { break; }
        file.write_all(&buffer[..count]).map_err(|_| "maintenance.download.cache_unwritable")?;
        copied += count as u64;
    }
    file.flush().and_then(|_| file.sync_all()).map_err(|_| "maintenance.download.flush_failed")?;
    drop(file);
    if copied < download.size_bytes { return Err("maintenance.download.interrupted".into()); }
    if copied > download.size_bytes { return Err("maintenance.download.size_mismatch".into()); }
    verify_file(&partial, download.size_bytes, &download.sha256)?;
    fs::rename(&partial, &path).map_err(|_| "maintenance.download.commit_failed")?;
    Ok(path)
}

pub(crate) fn obtain(context: &ManagedContext, download: &Download, client: &Client) -> MaintenanceResult<PathBuf> {
    download.validate()?;
    if let Some(path) = verified_cache(context, download)? { return Ok(path); }
    ordered_sources(&dependency_sources(&download.url)?, |source| {
        let response = dependency_response(client, source)?;
        if response.content_length().is_some_and(|size| size != download.size_bytes) { return Err("maintenance.download.size_mismatch".into()); }
        save_response(context, download, response)
    })
}

const DOWNLOAD_WORKERS: usize = 4;

fn validate_batch(downloads: &[DependencyArtifact]) -> MaintenanceResult<()> {
    let mut names = std::collections::BTreeSet::new();
    let mut github_ids = std::collections::BTreeSet::new();
    for download in downloads {
        download.validate()?;
        if !names.insert(download.name().to_ascii_lowercase()) {
            return Err("maintenance.download.duplicate_artifact_name".into());
        }
        if matches!(download, DependencyArtifact::Github(file) if !github_ids.insert(file.github_asset_id)) {
            return Err("maintenance.download.duplicate_release_asset_id".into());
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

pub(crate) fn obtain_many(context: &ManagedContext, downloads: &[DependencyArtifact], client: &Client) -> MaintenanceResult<Vec<PathBuf>> {
    use crate::updates::github;
    obtain_many_with(context, downloads, || github::authorized_release_token(context, client),
        |artifact| obtain(context, artifact, client), |artifact, token| {
            let response = github::dependency_asset(client, artifact, token)?;
            if response.content_length().is_some_and(|size| size != artifact.size_bytes) {
                return Err("maintenance.download.size_mismatch".into());
            }
            save_response(context, &artifact.cache_descriptor(), response)
        })
}

fn obtain_many_with(
    context: &ManagedContext,
    downloads: &[DependencyArtifact],
    authorize: impl FnOnce() -> MaintenanceResult<String>,
    vendor: impl Fn(&Download) -> MaintenanceResult<PathBuf> + Sync,
    release: impl Fn(&GithubWheelAsset, &str) -> MaintenanceResult<PathBuf> + Sync,
) -> MaintenanceResult<Vec<PathBuf>> {
    validate_batch(downloads)?;
    // Managed directory creation is deliberately serialized; workers only touch distinct artifacts.
    let mut jobs = Vec::with_capacity(downloads.len());
    let mut needs_authorization = false;
    for download in downloads {
        let cached = match download {
            DependencyArtifact::Vendor(artifact) => {
                context.directory(&format!("cache/{}", artifact.sha256))?;
                None
            }
            DependencyArtifact::Github(artifact) => {
                let cached = verified_cache(context, &artifact.cache_descriptor())?;
                needs_authorization |= cached.is_none();
                cached
            }
        };
        jobs.push((download, cached));
    }
    let token = if needs_authorization { Some(authorize()?) } else { None };
    obtain_in_batches(&jobs, |(download, cached)| match (download, cached) {
        (_, Some(path)) => Ok(path.clone()),
        (DependencyArtifact::Vendor(artifact), None) => vendor(artifact),
        (DependencyArtifact::Github(artifact), None) => release(artifact,
            token.as_deref().ok_or("maintenance.github.authorization_required")?),
    })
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
        let mut builder = Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8)).timeout(Duration::from_secs(25));
        // Prove the official path without downloading any mirror again.
        for alternate in dependency_sources(&wheel.url).unwrap().iter().skip(1) {
            builder = builder.resolve_to_addrs(alternate.host_str().unwrap(), &[]);
        }
        let client = builder.build().unwrap();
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
    }

    #[test]
    fn dependency_fallback_is_ordered_and_never_hides_integrity_or_disk_errors() {
        let sources = dependency_sources("https://files.pythonhosted.org/packages/aa/example.whl").unwrap();
        let mut visited = Vec::new();
        let result = ordered_sources(&sources, |source| {
            visited.push(source.clone());
            if visited.len() < 3 { Err("maintenance.download.network_failed".into()) } else { Ok(42) }
        }).unwrap();
        assert_eq!(result, 42);
        assert_eq!(visited, sources);
        for error in ["maintenance.download.integrity_failed", "maintenance.download.size_mismatch",
            "maintenance.download.cache_unwritable", "maintenance.download.redirect_not_admitted"] {
            let mut calls = 0;
            let result: MaintenanceResult<()> = ordered_sources(&sources, |_| { calls += 1; Err(error.into()) });
            assert_eq!(result.unwrap_err(), error);
            assert_eq!(calls, 1);
        }
        let mut calls = 0;
        assert_eq!(ordered_sources(&sources, |_| { calls += 1; Ok(()) }).unwrap(), ());
        assert_eq!(calls, 1);
        let unavailable: MaintenanceResult<()> = ordered_sources(&sources, |_| Err("maintenance.download.source_unavailable".into()));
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
        let wrap = |items: &[Download]| items.iter().cloned().map(DependencyArtifact::Vendor).collect::<Vec<_>>();
        assert_eq!(validate_batch(&wrap(&items)).unwrap_err(), "maintenance.download.duplicate_artifact_name");
        items[1].name = "other.whl".into();
        items[1].url = "https://untrusted.example/other.whl".into();
        assert!(validate_batch(&wrap(&items)).is_err());
    }

    fn publisher_asset() -> GithubWheelAsset {
        GithubWheelAsset { name: "jieba-0.42.1-py3-none-any.whl".into(), github_asset_id: 42,
            size_bytes: 3, sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into() }
    }

    #[test]
    fn github_wheel_schema_is_exclusive_and_anonymous_github_urls_remain_rejected() {
        let artifact = publisher_asset();
        let mut value = serde_json::to_value(&artifact).unwrap();
        assert!(serde_json::from_value::<DependencyArtifact>(value.clone()).unwrap().validate().is_ok());
        value["url"] = serde_json::json!("https://github.com/fubukinoneco/yichen/releases/download/v0.1.2/asset.whl");
        assert!(serde_json::from_value::<DependencyArtifact>(value.clone()).is_err());
        value.as_object_mut().unwrap().remove("github_asset_id");
        assert!(serde_json::from_value::<DependencyArtifact>(value).unwrap().validate().is_err());
        for invalid in [GithubWheelAsset { github_asset_id: 0, ..artifact.clone() },
            GithubWheelAsset { size_bytes: MAX_ASSET + 1, ..artifact.clone() },
            GithubWheelAsset { name: "other-0.42.1-py3-none-any.whl".into(), ..artifact }] {
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn verified_private_release_cache_skips_authorization_and_rejects_same_size_tampering() {
        use crate::managed::deps::tests::Fixture;
        let fixture = Fixture::new();
        let artifact = publisher_asset();
        let saved = save_response(&fixture.context, &artifact.cache_descriptor(), &b"abc"[..]).unwrap();
        let plan = [DependencyArtifact::Github(artifact)];
        let obtain = || obtain_many_with(&fixture.context, &plan, || panic!("must not authorize a cached asset"),
            |_| panic!("no vendor artifact"), |_, _| panic!("must not download a cached asset"));
        assert_eq!(obtain().unwrap(), [saved.clone()]);
        fs::write(saved, b"def").unwrap();
        assert_eq!(obtain().unwrap_err(), "maintenance.download.integrity_failed");
    }

    #[test]
    fn private_release_authorizes_once_for_missing_assets_and_never_falls_back() {
        use crate::managed::deps::tests::Fixture;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let fixture = Fixture::new();
        let first = publisher_asset();
        let second = GithubWheelAsset { name: "distance-0.1.3-py3-none-any.whl".into(), github_asset_id: 43, ..first.clone() };
        let plan = [DependencyArtifact::Github(first), DependencyArtifact::Github(second)];
        let calls = AtomicUsize::new(0);
        let downloads = AtomicUsize::new(0);
        let result = obtain_many_with(&fixture.context, &plan, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok("fixture-token".into())
        }, |_| panic!("never use anonymous fallback"), |asset, token| {
            assert_eq!(token, "fixture-token");
            downloads.fetch_add(1, Ordering::SeqCst);
            if asset.github_asset_id == 43 { return Err("maintenance.dependencies.release_asset_binding_mismatch".into()); }
            Ok(PathBuf::from(&asset.name))
        });
        assert_eq!(result.unwrap_err(), "maintenance.dependencies.release_asset_binding_mismatch");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn asset_url_targets_the_exact_windows_release_repository() {
        assert_eq!(asset_url(42).unwrap(), "https://api.github.com/repos/fubukinoneco/yichen/releases/assets/42");
        assert_eq!(asset_url(0).unwrap_err(), "maintenance.update.asset_invalid");
    }

    #[test]
    fn redirect_builds_an_uncredentialed_request_only_to_exact_asset_hosts() {
        let client = client().unwrap();
        let request = redirect_request(&client, "https://release-assets.githubusercontent.com/example?short=secret")
            .unwrap().build().unwrap();
        for header in ["authorization", "cookie", "referer", "x-github-api-version"] {
            assert!(!request.headers().contains_key(header));
        }
        for bad in ["http://release-assets.githubusercontent.com/example", "https://api.github.com/repos/evil",
            "https://release-assets.githubusercontent.com.evil.test/file", "https://token@objects.githubusercontent.com/file", "https://objects.githubusercontent.com:8443/file"] {
            assert!(redirect_request(&client, bad).is_err());
        }
    }
}
