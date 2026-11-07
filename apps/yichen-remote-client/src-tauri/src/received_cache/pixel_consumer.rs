//! View-only facade over the original appearance authority and received cache.
//! Registered as a child of authority; no alternate resource or byte channel.
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_interconnect::client::random_hex;

use crate::SourceSelection;

use super::{
    MetadataRead, NativeAppearanceAuthority, READ_DEADLINE, local_error,
};
use crate::received_cache::{
    CacheError, CacheLease, CacheSourceIdentity, NativeAppearanceRead, NativeReceivedBodyStorage, ReceivedBodyStorage,
    ReceivedCache, is_lower_hex,
    metadata::{AppearanceDescribe, MANIFEST_MAX_BYTES, PART_BYTES},
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PixelCacheActivity {
    storage_owner: String,
    source: CacheSourceIdentity,
    scope_epoch: String,
    source_revision: String,
    session_id: String,
    member_id: String,
    policy_generation: u64,
}

pub(crate) fn pixel_cache_activity(authority: &NativeAppearanceAuthority) -> Result<PixelCacheActivity, CacheError> {
    authority.current()?;
    Ok(PixelCacheActivity {
        storage_owner: authority.storage_owner().into(),
        source: authority.source.clone(),
        scope_epoch: authority.scope.epoch.clone(),
        source_revision: authority.scope.source_revision.clone(),
        session_id: authority.session.session_id.clone(),
        member_id: authority.session.member_id.clone().ok_or(CacheError::InvalidRead)?,
        policy_generation: authority.session.policy_generation,
    })
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PixelAppearanceAssetRequest {
    pub member_id: String,
    pub content_version: String,
    pub asset_id: String,
}

impl PixelAppearanceAssetRequest {
    fn validate(&self) -> Result<(), CacheError> {
        if !is_lower_hex(&self.member_id, 32)
            || !is_lower_hex(&self.content_version, 64)
            || !is_lower_hex(&self.asset_id, 32)
        {
            return Err(CacheError::InvalidRead);
        }
        Ok(())
    }

    fn qualifies(&self, read: &NativeAppearanceRead) -> bool {
        self.member_id == read.target_member_id()
            && self.content_version == read.publication_version()
            && self.asset_id == read.asset_id()
    }
}

#[derive(Serialize)]
pub(crate) struct PixelImageOpen {
    pub view_id: String,
    pub lease_id: String,
    pub member_id: String,
    pub content_version: String,
    pub asset_id: String,
    pub url: String,
    pub mime_type: &'static str,
    pub size_bytes: u64,
    pub sha256: String,
    // None means this caller reused the cache/flight, not that drain completed.
    pub receive_resources_draining: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PixelManifestPart {
    member_id: String,
    person_id: String,
    content_version: String,
    total_byte_length: usize,
    byte_offset: usize,
    next_byte_offset: usize,
    eof: bool,
    cached: bool,
    fragment: String,
}

impl PixelManifestPart {
    fn validate(&self, member: &str, version: &str, offset: usize) -> Result<(), CacheError> {
        let length = self.fragment.len();
        let end = offset.checked_add(length).ok_or(CacheError::Integrity)?;
        if self.member_id != member
            || !is_lower_hex(&self.person_id, 64)
            || self.content_version != version
            || self.total_byte_length == 0
            || self.total_byte_length > MANIFEST_MAX_BYTES
            || self.byte_offset != offset
            || self.next_byte_offset != end
            || end > self.total_byte_length
            || length == 0
            || length > PART_BYTES
            || end < self.total_byte_length && length < PART_BYTES - 3
            || self.eof != (end == self.total_byte_length)
            || self.cached
        {
            return Err(CacheError::Integrity);
        }
        Ok(())
    }
}

struct PixelImage {
    read: NativeAppearanceRead,
    lease: CacheLease,
    active_reads: Arc<AtomicUsize>,
    live: AtomicBool,
}

pub(crate) struct PixelAppearanceView {
    id: String,
    authority: Arc<NativeAppearanceAuthority>,
    cache: Arc<ReceivedCache>,
    receiver: Arc<NativeReceivedBodyStorage>,
    images: Mutex<BTreeMap<String, Arc<PixelImage>>>,
    live: AtomicBool,
}

impl PixelAppearanceView {
    /// Core supplies its existing unique cache owner and a current native port.
    /// A reconnect must controlled_reopen that owner, never create a second one.
    pub(crate) fn new(
        authority: Arc<NativeAppearanceAuthority>,
        cache: Arc<ReceivedCache>,
        receiver: Arc<NativeReceivedBodyStorage>,
    ) -> Result<Arc<Self>, CacheError> {
        authority.current()?;
        if cache.storage.owner_id() != authority.storage_owner()
            || receiver.owner_id() != authority.storage_owner()
        {
            return Err(CacheError::OwnerChanged);
        }
        Ok(Arc::new(Self {
            id: random_hex::<16>().map_err(local_error)?,
            authority,
            cache,
            receiver,
            images: Mutex::default(),
            live: AtomicBool::new(true),
        }))
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    fn matches_selection(&self, selection: &SourceSelection) -> bool {
        selection.scope_epoch == self.authority.scope.epoch
            && selection.workspace_id == self.authority.scope.workspace_id
            && selection.source_revision == self.authority.scope.source_revision
    }

    fn current(&self) -> Result<(), CacheError> {
        if !self.live.load(Ordering::Acquire) {
            return Err(CacheError::ContextChanged);
        }
        self.authority.current()?;
        if !self.live.load(Ordering::Acquire) {
            return Err(CacheError::ContextChanged);
        }
        Ok(())
    }

    pub(crate) fn describe(&self, member_id: &str) -> Result<Value, CacheError> {
        if !is_lower_hex(member_id, 32) {
            return Err(CacheError::InvalidRead);
        }
        self.current()?;
        let (client, _) = self.authority.current()?;
        let _work = client.admit().map_err(local_error)?;
        let data = self.authority.send(
            MetadataRead::Describe { member: member_id },
            Instant::now() + READ_DEADLINE,
        )?;
        let describe: AppearanceDescribe =
            serde_json::from_value(data.clone()).map_err(|_| CacheError::Integrity)?;
        describe.validate(member_id)?;
        self.current()?;
        Ok(data)
    }

    pub(crate) fn manifest_part(
        &self,
        member_id: &str,
        content_version: &str,
        byte_offset: usize,
    ) -> Result<PixelManifestPart, CacheError> {
        if !is_lower_hex(member_id, 32)
            || !is_lower_hex(content_version, 64)
            || byte_offset >= MANIFEST_MAX_BYTES
        {
            return Err(CacheError::InvalidRead);
        }
        self.current()?;
        let (client, _) = self.authority.current()?;
        let _work = client.admit().map_err(local_error)?;
        let part = serde_json::from_value(self.authority.send(
            MetadataRead::Manifest {
                member: member_id,
                version: content_version,
                offset: byte_offset,
            },
            Instant::now() + READ_DEADLINE,
        )?)
        .map_err(|_| CacheError::Integrity)?;
        let part: PixelManifestPart = part;
        part.validate(member_id, content_version, byte_offset)?;
        self.current()?;
        Ok(part)
    }

    pub(crate) fn open(&self, request: &PixelAppearanceAssetRequest) -> Result<PixelImageOpen, CacheError> {
        request.validate()?;
        self.current()?;
        let read = self.authority.read(&request.member_id, &request.asset_id)?;
        if !request.qualifies(&read) {
            return Err(CacheError::ContextChanged);
        }
        // Only the original receiver callback reports a new driver's drain fact.
        let mut receive_resources_draining = None;
        let lease = self.cache.get_or_receive(&read, self.authority.as_ref(), |read, intent, origin| {
            let outcome = self.receiver.receive(self.authority.as_ref(), read, intent, origin)?;
            receive_resources_draining = Some(outcome.resources_draining);
            Ok(outcome.body)
        })?;
        self.current()?;
        let lease_id = random_hex::<16>().map_err(local_error)?;
        let mut images = self.images.lock().map_err(|_| CacheError::StorageUnavailable)?;
        self.current()?;
        // The original cache's descriptor bound also bounds live display handles.
        if images.len() >= self.cache.limits.entries {
            return Err(CacheError::Limited);
        }
        if images.contains_key(&lease_id) {
            return Err(CacheError::Integrity);
        }
        let active_reads = images.values()
            .find(|image| image.read.key == read.key)
            .map(|image| image.active_reads.clone())
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        let result = PixelImageOpen {
            view_id: self.id.clone(),
            lease_id: lease_id.clone(),
            member_id: read.target_member_id().into(),
            content_version: read.publication_version().into(),
            asset_id: read.asset_id().into(),
            url: managed_url(&self.id, &lease_id),
            mime_type: "image/png",
            size_bytes: read.expected.total_bytes,
            sha256: read.expected.sha256.clone(),
            receive_resources_draining,
        };
        images.insert(lease_id, Arc::new(PixelImage {
            read, lease, active_reads, live: AtomicBool::new(true),
        }));
        Ok(result)
    }

    /// Local display release needs no fresh Host permission and deletes no body.
    pub(crate) fn release(&self, lease_id: &str) -> Result<(), CacheError> {
        if !is_lower_hex(lease_id, 32) {
            return Err(CacheError::InvalidRead);
        }
        if let Some(image) = self.images.lock().map_err(|_| CacheError::StorageUnavailable)?.remove(lease_id) {
            image.live.store(false, Ordering::Release);
        }
        Ok(())
    }

    pub(crate) fn close(&self) -> Result<(), CacheError> {
        self.live.store(false, Ordering::Release);
        self.authority.close_view();
        let images = std::mem::take(&mut *self.images.lock().map_err(|_| CacheError::StorageUnavailable)?);
        for image in images.into_values() {
            image.live.store(false, Ordering::Release);
        }
        // Dropping display pins cannot cancel an accepted original transfer.
        Ok(())
    }
}

/// Display registrations only. Core owns the received cache and native lifecycle.
#[derive(Default)]
pub(crate) struct PixelMediaSources {
    views: Mutex<BTreeMap<String, Arc<PixelAppearanceView>>>,
}

impl PixelMediaSources {
    pub(crate) fn attach(&self, view: Arc<PixelAppearanceView>) -> Result<String, CacheError> {
        view.current()?;
        let mut views = self.views.lock().map_err(|_| CacheError::StorageUnavailable)?;
        if views.len() >= view.cache.limits.waiting_views {
            return Err(CacheError::Limited);
        }
        let id = view.id.clone();
        if views.contains_key(&id) {
            return Err(CacheError::Integrity);
        }
        view.current()?;
        views.insert(id.clone(), view);
        Ok(id)
    }

    pub(crate) fn view(&self, selection: &SourceSelection, view_id: &str) -> Result<Arc<PixelAppearanceView>, CacheError> {
        if !is_lower_hex(view_id, 32) {
            return Err(CacheError::InvalidRead);
        }
        let view = self.views.lock().map_err(|_| CacheError::StorageUnavailable)?
            .get(view_id).cloned().ok_or(CacheError::ContextChanged)?;
        if !view.matches_selection(selection) {
            return Err(CacheError::ContextChanged);
        }
        Ok(view)
    }

    pub(crate) fn close(&self, selection: &SourceSelection, view_id: &str) -> Result<(), CacheError> {
        let view = self.view(selection, view_id)?;
        view.close()?;
        let mut views = self.views.lock().map_err(|_| CacheError::StorageUnavailable)?;
        if views.get(view_id).is_some_and(|original| Arc::ptr_eq(original, &view)) {
            views.remove(view_id);
        }
        Ok(())
    }

    pub(crate) fn retire(&self) -> Result<(), CacheError> {
        let views = std::mem::take(&mut *self.views.lock().map_err(|_| CacheError::StorageUnavailable)?);
        let mut result = Ok(());
        for view in views.into_values() {
            if let Err(error) = view.close() { result = Err(error); }
        }
        result
    }

    pub(crate) fn has_views(&self) -> Result<bool, CacheError> {
        Ok(!self.views.lock().map_err(|_| CacheError::StorageUnavailable)?.is_empty())
    }

    pub(crate) fn retire_stale(&self) -> Result<(), CacheError> {
        let mut views = self.views.lock().map_err(|_| CacheError::StorageUnavailable)?;
        let stale = views.iter().filter(|(_, view)| view.current().is_err())
            .map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let mut result = Ok(());
        for id in stale {
            if let Some(view) = views.remove(&id) {
                if let Err(error) = view.close() { result = Err(error); }
            }
        }
        result
    }
}

fn managed_url(view: &str, lease: &str) -> String {
    crate::component_media_sources::managed_url(&format!("pixel/{view}/{lease}"))
}

fn managed_ids<'a>(scheme: Option<&str>, authority: Option<&str>, path: &'a str, query: bool) -> Option<(&'a str, &'a str)> {
    if query || !matches!((scheme, authority),
        (Some("http"), Some("yichen-media.localhost")) | (Some("yichen-media"), Some("localhost"))) {
        return None;
    }
    let (view, lease) = path.strip_prefix("/pixel/")?.split_once('/')?;
    (is_lower_hex(view, 32) && is_lower_hex(lease, 32)).then_some((view, lease))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImagePlan {
    start: u64,
    length: u64,
    ranged: bool,
    head: bool,
}

fn plan(head: bool, range: Option<&str>, total: u64) -> Result<ImagePlan, ()> {
    if total == 0 || total > crate::received_cache::APPEARANCE_ASSET_MAX_BYTES {
        return Err(());
    }
    if head {
        return Ok(ImagePlan { start: 0, length: total, ranged: false, head: true });
    }
    let range = yichen_files::media_range::parse_range(range, total)?;
    let (start, end, ranged) = match range {
        None => (0, total - 1, false),
        Some((start, end)) => (start, end.unwrap_or(total - 1), true),
    };
    Ok(ImagePlan { start, length: end - start + 1, ranged, head: false })
}

#[cfg(feature = "shell")]
pub(crate) struct PixelImageRead {
    view: Arc<PixelAppearanceView>,
    image: Arc<PixelImage>,
    plan: ImagePlan,
    origin: Option<String>,
    _permit: crate::component_media_sources::ReadPermit,
}

#[cfg(feature = "shell")]
impl PixelMediaSources {
    /// Try-only UI admission. Current Host/cache proofs run only in the worker.
    pub(crate) fn admit_protocol(&self, request: &wry::http::Request<Vec<u8>>) -> Result<PixelImageRead, wry::http::Response<Vec<u8>>> {
        use wry::http::{Method, header};
        if request.method() != Method::GET && request.method() != Method::HEAD {
            let mut response = protocol_error(405);
            response.headers_mut().insert(header::ALLOW, "GET, HEAD".parse().expect("fixed methods"));
            return Err(response);
        }
        let uri = request.uri();
        let (view_id, lease_id) = managed_ids(uri.scheme_str(), uri.authority().map(|authority| authority.as_str()),
            uri.path(), uri.query().is_some()).ok_or_else(|| protocol_error(404))?;
        if !request.body().is_empty() { return Err(protocol_error(404)); }
        let origin = request.headers().get(header::ORIGIN).map(|value| value.to_str()).transpose()
            .map_err(|_| protocol_error(403))?;
        if origin.is_some_and(|origin| !matches!(origin, "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost")) {
            return Err(protocol_error(403));
        }
        let view = self.views.try_lock().map_err(|_| protocol_error(429))?
            .get(view_id).cloned().ok_or_else(|| protocol_error(404))?;
        if !view.live.load(Ordering::Acquire) || view.authority.closed.load(Ordering::Acquire) {
            return Err(protocol_error(404));
        }
        let image = view.images.try_lock().map_err(|_| protocol_error(429))?
            .get(lease_id).cloned().ok_or_else(|| protocol_error(404))?;
        if !image.live.load(Ordering::Acquire) { return Err(protocol_error(404)); }
        let head = request.method() == Method::HEAD;
        let range = if head { None } else {
            let values = request.headers().get_all(header::RANGE);
            let mut values = values.iter();
            let range = values.next();
            if values.next().is_some() { return Err(protocol_range_error(image.read.expected.total_bytes)); }
            range.map(|value| value.to_str()).transpose().map_err(|_| protocol_range_error(image.read.expected.total_bytes))?
        };
        let plan = plan(head, range, image.read.expected.total_bytes)
            .map_err(|_| protocol_range_error(image.read.expected.total_bytes))?;
        let permit = crate::component_media_sources::ReadPermit::acquire_managed(&image.active_reads)
            .ok_or_else(|| protocol_error(429))?;
        Ok(PixelImageRead { view, image, plan, origin: origin.map(str::to_owned), _permit: permit })
    }
}

#[cfg(feature = "shell")]
impl PixelImageRead {
    /// The caller keeps this read alive until its async responder accepts bytes.
    pub(crate) fn response(&self) -> wry::http::Response<Vec<u8>> {
        let read = || -> Result<Vec<u8>, CacheError> {
            self.view.current()?;
            if !self.image.live.load(Ordering::Acquire) { return Err(CacheError::ContextChanged); }
            let body = self.image.lease.with_current_bytes(self.view.authority.as_ref(), |bytes| {
                if bytes.len() as u64 != self.image.read.expected.total_bytes { return Err(CacheError::Integrity); }
                if self.plan.head { return Ok(Vec::new()); }
                let start = self.plan.start as usize;
                let end = (self.plan.start + self.plan.length) as usize;
                bytes.get(start..end).map(<[u8]>::to_vec).ok_or(CacheError::Integrity)
            })??;
            self.view.current()?;
            if !self.image.live.load(Ordering::Acquire) { return Err(CacheError::ContextChanged); }
            Ok(body)
        };
        let result = read();
        let mut response = match result {
            Ok(body) => {
                let mut response = wry::http::Response::builder().status(if self.plan.ranged { 206 } else { 200 })
                    .header("Content-Type", "image/png").header("Accept-Ranges", "bytes")
                    .header("Content-Length", self.plan.length.to_string()).header("Cache-Control", "no-store")
                    .header("X-Content-Type-Options", "nosniff");
                if self.plan.ranged {
                    response = response.header("Content-Range", format!("bytes {}-{}/{}", self.plan.start,
                        self.plan.start + self.plan.length - 1, self.image.read.expected.total_bytes));
                }
                response.body(body).unwrap_or_else(|_| protocol_error(500))
            }
            Err(CacheError::Busy | CacheError::Limited) => protocol_error(429),
            Err(_) => protocol_error(404),
        };
        if let Some(origin) = &self.origin {
            response.headers_mut().insert("Access-Control-Allow-Origin", origin.parse().expect("validated local origin"));
            response.headers_mut().insert("Vary", "Origin".parse().expect("fixed vary field"));
        }
        response
    }
}

#[cfg(feature = "shell")]
fn protocol_error(status: u16) -> wry::http::Response<Vec<u8>> {
    let mut response = wry::http::Response::builder().status(status)
        .header("Content-Length", "0").header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff");
    if status == 429 { response = response.header("Retry-After", "1"); }
    response.body(Vec::new()).expect("fixed managed image response")
}

#[cfg(feature = "shell")]
fn protocol_range_error(total: u64) -> wry::http::Response<Vec<u8>> {
    let mut response = protocol_error(416);
    response.headers_mut().insert("Content-Range", format!("bytes */{total}").parse().expect("numeric image size"));
    response.headers_mut().insert("Accept-Ranges", "bytes".parse().expect("fixed range unit"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_bridge_accepts_only_original_appearance_identity_not_renderer_authority() {
        let request = serde_json::json!({"member_id":"1".repeat(32),"content_version":"2".repeat(64),"asset_id":"3".repeat(32)});
        serde_json::from_value::<PixelAppearanceAssetRequest>(request.clone()).unwrap().validate().unwrap();
        for key in ["url", "path", "sha256", "byte_length", "owner_person", "directory_ref", "provider_ref"] {
            let mut forged = request.clone();
            forged[key] = Value::String("forged".into());
            assert!(serde_json::from_value::<PixelAppearanceAssetRequest>(forged).is_err());
        }
    }

    #[test]
    fn managed_image_route_is_exact_and_not_a_file_or_host_url() {
        let view = "1".repeat(32);
        let lease = "2".repeat(32);
        let path = format!("/pixel/{view}/{lease}");
        assert_eq!(managed_ids(Some("http"), Some("yichen-media.localhost"), &path, false), Some((view.as_str(), lease.as_str())));
        assert!(managed_ids(Some("yichen-media"), Some("localhost"), &path, false).is_some());
        for (scheme, host, path, query) in [
            ("file", "localhost", path.clone(), false),
            ("https", "host.invalid", path.clone(), false),
            ("http", "yichen-media.localhost:80", path.clone(), false),
            ("http", "yichen-media.localhost", path.clone(), true),
            ("http", "yichen-media.localhost", format!("{path}/extra"), false),
            ("http", "yichen-media.localhost", format!("/pixel/%31/{lease}"), false),
        ] {
            assert!(managed_ids(Some(scheme), Some(host), &path, query).is_none());
        }
    }

    #[test]
    fn image_response_is_original_bounded_png_and_uses_original_range_parser() {
        assert_eq!(plan(false, None, 12).unwrap(), ImagePlan { start: 0, length: 12, ranged: false, head: false });
        assert_eq!(plan(false, Some("bytes=2-4"), 12).unwrap(), ImagePlan { start: 2, length: 3, ranged: true, head: false });
        assert_eq!(plan(false, Some("bytes=-3"), 12).unwrap().start, 9);
        assert_eq!(plan(true, Some("not a range"), 12).unwrap().length, 12);
        assert!(plan(false, Some("bytes=0-1,3-4"), 12).is_err());
        assert!(plan(false, None, 0).is_err());
        assert!(plan(false, None, 1_400_001).is_err());
    }

    #[test]
    fn manifest_bridge_preserves_fixed_metadata_only_and_exact_utf8_offsets() {
        let member = "1".repeat(32);
        let version = "2".repeat(64);
        let mut part = PixelManifestPart {
            member_id: member.clone(), person_id: "3".repeat(64), content_version: version.clone(),
            total_byte_length: 3, byte_offset: 0, next_byte_offset: 3,
            eof: true, cached: false, fragment: "abc".into(),
        };
        part.validate(&member, &version, 0).unwrap();
        part.cached = true;
        assert_eq!(part.validate(&member, &version, 0), Err(CacheError::Integrity));
        part.cached = false;
        part.next_byte_offset = 2;
        assert_eq!(part.validate(&member, &version, 0), Err(CacheError::Integrity));
        assert_eq!(part.validate(&"4".repeat(32), &version, 0), Err(CacheError::Integrity));
    }
}
