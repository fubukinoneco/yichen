mod protocol;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering}},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use yichen_contracts::{MediaSourceFingerprintRequest, MediaSourceFingerprintResult,
    MediaSourceKind, MediaSourceOpenRequest, MediaSourceOpenResult,
    MediaSourceReleaseRequest, MediaSourceReleaseResult};
use yichen_interconnect::client::{ClientError, random_hex, unix_time_ms};

use crate::{component_file_assets::{ComponentFileAssets, HeldMediaFile}, component_projection::PortLease,
    native_files::media_port::{CapturedFileMedia, NativeMediaFile}, state::NativeWork};

#[cfg(feature = "shell")]
pub(crate) use protocol::MediaRead;
#[cfg(feature = "shell")]
pub(crate) use protocol::ReadPermit;

const TTL_MS: u64 = 86_400_000;
const RENEW_WINDOW_MS: u64 = 43_200_000;
const MAX_SOURCES: usize = 256;
const NATIVE_READ_BYTES: u32 = 1_048_576;
const FINGERPRINT_DEADLINE: Duration = Duration::from_secs(600);
static ACTIVE_SOURCES: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_HASH: AtomicBool = AtomicBool::new(false);

pub(crate) struct ComponentMediaSources {
    live: Arc<AtomicBool>,
    sources: Mutex<BTreeMap<String, Arc<MediaLease>>>,
}

#[derive(serde::Serialize)]
pub(crate) struct CanonicalMediaOpen {
    pub source: MediaSourceOpenResult,
    pub resources_draining: bool,
}

impl Default for ComponentMediaSources {
    fn default() -> Self {
        Self { live: Arc::new(AtomicBool::new(true)), sources: Mutex::new(BTreeMap::new()) }
    }
}

struct MediaLease {
    port: Weak<PortLease>,
    owner_live: Arc<AtomicBool>,
    live: AtomicBool,
    expires_at: AtomicU64,
    held: HeldMediaSource,
    mime_type: String,
    fingerprint: Mutex<Option<String>>,
    active_reads: Arc<AtomicUsize>,
    _slot: SourceSlot,
}

struct SourceSlot;
impl Drop for SourceSlot {
    fn drop(&mut self) { ACTIVE_SOURCES.fetch_sub(1, Ordering::AcqRel); }
}

#[derive(Clone)]
enum HeldMediaSource { Local(HeldMediaFile), Canonical(NativeMediaFile) }

impl HeldMediaSource {
    fn size_bytes(&self) -> u64 {
        match self { Self::Local(file) => file.size_bytes(), Self::Canonical(file) => file.size_bytes() }
    }
    fn validate(&self) -> Result<(), ClientError> {
        match self { Self::Local(file) => file.validate(), Self::Canonical(file) => file.validate() }
    }
    fn authorize_read(&self, original_work: Option<&NativeWork>) -> Result<(), ClientError> {
        match self { Self::Local(_) => Ok(()), Self::Canonical(file) => file.authorize_read(original_work) }
    }
    fn read_range(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, ClientError> {
        match self { Self::Local(file) => file.read_range(offset, length), Self::Canonical(file) => file.read_range(offset, length) }
    }
    fn release_owned(&self, original_work: Option<&NativeWork>) -> Result<(), ClientError> {
        match self { Self::Local(_) => Ok(()), Self::Canonical(file) => file.release_owned(original_work) }
    }
    fn is_canonical(&self) -> bool { matches!(self, Self::Canonical(_)) }
}

impl MediaLease {
    fn current(&self, port: &Arc<PortLease>, now: u64) -> Result<(), ClientError> {
        if !self.live.load(Ordering::Acquire) || !self.owner_live.load(Ordering::Acquire)
            || self.expires_at.load(Ordering::Acquire) <= now
            || !self.port.upgrade().is_some_and(|original| Arc::ptr_eq(&original, port))
            || !port.is_current()
        {
            return Err("media_source.reference_invalid".into());
        }
        Ok(())
    }
}

impl ComponentMediaSources {
    pub(crate) fn local_bound_tool_ids(&self) -> &'static [&'static str] {
        if !self.live.load(Ordering::Acquire) { return &[]; }
        yichen_standard_tools::component_local_media_tool_ids()
    }

    pub(crate) fn retire(&self) {
        self.live.store(false, Ordering::Release);
        if let Ok(mut sources) = self.sources.try_lock() {
            for source in sources.values() { source.live.store(false, Ordering::Release); }
            // Only native cleanup may remove an exact owned canonical body.
            // Local picker files are not caches and are never deleted here.
            sources.retain(|_, source| source.held.is_canonical());
        }
    }

    /// The existing native worker must call this after view retirement. It is
    /// not a transfer-cancel operation and performs no IO on the UI thread.
    pub(crate) fn cleanup_retired(&self, original_work: Option<&NativeWork>) -> Result<(), ClientError> {
        let now = unix_time_ms()?;
        let retired: Vec<_> = self.sources.lock().map_err(|_| "media_source.state_unavailable")?
            .iter().filter_map(|(id, source)| {
                if source.expires_at.load(Ordering::Acquire) <= now
                    || !source.port.upgrade().is_some_and(|port| port.locally_live()) {
                    source.live.store(false, Ordering::Release);
                }
                (!source.live.load(Ordering::Acquire)).then(|| (id.clone(), source.clone()))
            }).collect();
        let mut first_error = None;
        for (id, source) in retired {
            if let Err(error) = source.held.release_owned(original_work) {
                if first_error.is_none() { first_error = Some(error); }
                continue;
            }
            let mut sources = self.sources.lock().map_err(|_| "media_source.state_unavailable")?;
            if sources.get(&id).is_some_and(|original| Arc::ptr_eq(original, &source)) { sources.remove(&id); }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(crate) fn open(&self, port: Arc<PortLease>, files: &ComponentFileAssets,
        request: MediaSourceOpenRequest) -> Result<MediaSourceOpenResult, ClientError> {
        request.validate().map_err(|_| "media_source.request_invalid")?;
        self.scope(&port, &request.component_id, &request.instance_id)?;
        let held = files.media_file(port.clone(), &request.reference_id)?;
        let mime_type = detected_mime(held.display_name(), request.kind).ok_or("media_source.unsupported_format")?;
        if request.mime_type != mime_type || request.display_name != held.display_name()
            || held.size_bytes() == 0 || held.size_bytes() > 9_007_199_254_740_991
        {
            return Err("media_source.request_invalid".into());
        }
        held.validate()?;
        let now = unix_time_ms()?;
        let expires_at = now.checked_add(TTL_MS).ok_or("media_source.time_invalid")?;
        let source_id = format!("local-{}", random_hex::<32>()?);
        let mut sources = self.sources.lock().map_err(|_| "media_source.state_unavailable")?;
        sources.retain(|_, source| {
            let keep = source.live.load(Ordering::Acquire) && source.expires_at.load(Ordering::Acquire) > now
                && source.port.upgrade().is_some_and(|port| port.locally_live());
            if !keep { source.live.store(false, Ordering::Release); }
            keep || source.held.is_canonical()
        });
        if !increment_below(&ACTIVE_SOURCES, MAX_SOURCES) { return Err("media_source.capacity_reached".into()); }
        let slot = SourceSlot;
        self.scope(&port, &request.component_id, &request.instance_id)?;
        let result = MediaSourceOpenResult {
            source_id: source_id.clone(), url: managed_url(&source_id),
            content_fingerprint: None, display_name: held.display_name().into(), mime_type: mime_type.into(),
            size_bytes: held.size_bytes(), expires_at_unix_ms: expires_at,
        };
        result.validate().map_err(|_| "media_source.response_invalid")?;
        let source = Arc::new(MediaLease { port: Arc::downgrade(&port), owner_live: self.live.clone(),
            live: AtomicBool::new(true), expires_at: AtomicU64::new(expires_at), held: HeldMediaSource::Local(held),
            mime_type: mime_type.into(), fingerprint: Mutex::new(None), active_reads: Arc::new(AtomicUsize::new(0)), _slot: slot });
        sources.insert(source_id.clone(), source.clone());
        drop(sources);
        if let Err(error) = source.current(&port, unix_time_ms()?) {
            source.live.store(false, Ordering::Release);
            if let Ok(mut sources) = self.sources.lock() { sources.remove(&source_id); }
            return Err(error);
        }
        // A source cap is independent of the picker registry; no full-file read precedes playback.
        Ok(result)
    }

    pub(crate) fn open_canonical(&self, port: Arc<PortLease>, captured: &CapturedFileMedia,
        work: NativeWork, config: crate::native_files::NativeFileConfig, explicit_resume: bool)
        -> Result<CanonicalMediaOpen, ClientError> {
        self.scope(&port, captured.component_id(), captured.instance_id())?;
        let source_id = format!("canonical-{}", captured.result_id());
        let existing = self.sources.lock().map_err(|_| "media_source.state_unavailable")?.get(&source_id).cloned();
        if let Some(source) = existing {
            if !matches!(&source.held, HeldMediaSource::Canonical(file) if file.matches_capture(captured)) {
                return Err("transfer.conflict".into());
            }
            source.current(&port, unix_time_ms()?)?;
            source.held.authorize_read(Some(&work))?;
            source.held.validate()?;
            return canonical_result(&source_id, &source);
        }
        // Reserve the original display cap before starting a real transfer;
        // the canonical driver still owns its original two-bulk admission.
        // An unrelated uncertain cleanup keeps only its original cap; it
        // cannot prevent another healthy transfer from using a free slot.
        let _ = self.cleanup_retired(Some(&work));
        if !increment_below(&ACTIVE_SOURCES, MAX_SOURCES) { return Err("media_source.capacity_reached".into()); }
        let slot = SourceSlot;
        let held = captured.receive(port.clone(), work, config, explicit_resume)?;
        let expires_at = unix_time_ms()?.checked_add(TTL_MS).ok_or("media_source.time_invalid")?;
        let source = Arc::new(MediaLease { port: Arc::downgrade(&port), owner_live: self.live.clone(),
            live: AtomicBool::new(true), expires_at: AtomicU64::new(expires_at), mime_type: held.mime_type().into(),
            fingerprint: Mutex::new(Some(held.sha256().into())), held: HeldMediaSource::Canonical(held),
            active_reads: Arc::new(AtomicUsize::new(0)), _slot: slot });
        let result = canonical_result(&source_id, &source)?;
        self.sources.lock().map_err(|_| "media_source.state_unavailable")?.insert(source_id.clone(), source.clone());
        let publish = (|| {
            self.scope(&port, captured.component_id(), captured.instance_id())?;
            source.held.authorize_read(None)?;
            source.held.validate()?;
            source.current(&port, unix_time_ms()?)
        })();
        if let Err(error) = publish {
            source.live.store(false, Ordering::Release);
            let _ = self.cleanup_retired(None);
            return Err(error);
        }
        Ok(result)
    }

    pub(crate) fn release(&self, port: Arc<PortLease>, request: MediaSourceReleaseRequest, original_work: &NativeWork)
        -> Result<MediaSourceReleaseResult, ClientError> {
        request.validate().map_err(|_| "media_source.request_invalid")?;
        self.scope(&port, &request.component_id, &request.instance_id)?;
        let sources = self.sources.lock().map_err(|_| "media_source.state_unavailable")?;
        if sources.get(&request.source_id).is_some_and(|source|
            !source.port.upgrade().is_some_and(|original| Arc::ptr_eq(&original, &port)))
        {
            return Err("media_source.reference_invalid".into());
        }
        let removed = sources.get(&request.source_id).cloned();
        if let Some(source) = &removed { source.live.store(false, Ordering::Release); }
        drop(sources);
        if let Some(source) = &removed {
            source.held.release_owned(Some(original_work))?;
            let mut sources = self.sources.lock().map_err(|_| "media_source.state_unavailable")?;
            if sources.get(&request.source_id).is_some_and(|original| Arc::ptr_eq(original, source)) {
                sources.remove(&request.source_id);
            }
        }
        self.scope(&port, &request.component_id, &request.instance_id)?;
        Ok(MediaSourceReleaseResult { source_id: request.source_id, released: removed.is_some() })
    }

    pub(crate) fn fingerprint(&self, port: Arc<PortLease>, request: MediaSourceFingerprintRequest, original_work: &NativeWork)
        -> Result<MediaSourceFingerprintResult, ClientError> {
        request.validate().map_err(|_| "media_source.request_invalid")?;
        self.scope(&port, &request.component_id, &request.instance_id)?;
        let source = self.lookup(&request.source_id)?;
        let deadline = Instant::now().checked_add(FINGERPRINT_DEADLINE).ok_or("media_source.time_invalid")?;
        source.current(&port, unix_time_ms()?)?;
        source.held.authorize_read(Some(original_work))?;
        source.held.validate()?;
        if let Some(fingerprint) = source.fingerprint.lock().map_err(|_| "media_source.state_unavailable")?.clone() {
            source.current(&port, unix_time_ms()?)?;
            return Ok(MediaSourceFingerprintResult { source_id: request.source_id, content_fingerprint: fingerprint });
        }
        let _hash = HashPermit::acquire()?;
        let mut held = source.held.clone();
        let mut hasher = Sha256::new();
        let mut offset = 0;
        while offset < held.size_bytes() {
            source.current(&port, unix_time_ms()?)?;
            if Instant::now() >= deadline { return Err("media_source.fingerprint_timeout".into()); }
            // Range consumers have priority. The held facade and each read are independent;
            // neither the registry nor a file-wide mutex spans the scan.
            if source.active_reads.load(Ordering::Acquire) != 0 {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let length = (held.size_bytes() - offset).min(u64::from(NATIVE_READ_BYTES)) as u32;
            let bytes = held.read_range(offset, length)?;
            if bytes.len() != length as usize { return Err("media_source.reference_invalid".into()); }
            hasher.update(&bytes);
            offset += u64::from(length);
            std::thread::sleep(Duration::from_millis(1));
        }
        held.validate()?;
        if Instant::now() >= deadline { return Err("media_source.fingerprint_timeout".into()); }
        source.current(&port, unix_time_ms()?)?;
        let fingerprint = format!("{:x}", hasher.finalize());
        *source.fingerprint.lock().map_err(|_| "media_source.state_unavailable")? = Some(fingerprint.clone());
        source.current(&port, unix_time_ms()?)?;
        let result = MediaSourceFingerprintResult { source_id: request.source_id, content_fingerprint: fingerprint };
        result.validate().map_err(|_| "media_source.response_invalid")?;
        Ok(result)
    }

    fn scope(&self, port: &Arc<PortLease>, component: &str, instance: &str) -> Result<(), ClientError> {
        if !self.live.load(Ordering::Acquire) || component != port.instance.component_id
            || instance != port.instance.instance_id || !port.is_current()
        {
            return Err("remote.request_context_changed".into());
        }
        Ok(())
    }

    fn lookup(&self, id: &str) -> Result<Arc<MediaLease>, ClientError> {
        self.sources.lock().map_err(|_| "media_source.state_unavailable")?
            .get(id).cloned().ok_or_else(|| "media_source.reference_invalid".into())
    }
}

struct HashPermit;
impl HashPermit {
    fn acquire() -> Result<Self, ClientError> {
        ACTIVE_HASH.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "media_source.fingerprint_busy")?;
        Ok(Self)
    }
}
impl Drop for HashPermit {
    fn drop(&mut self) { ACTIVE_HASH.store(false, Ordering::Release); }
}

fn increment_below(counter: &AtomicUsize, maximum: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= maximum { return false; }
        match counter.compare_exchange_weak(current, current + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(value) => current = value,
        }
    }
}

pub(crate) fn detected_mime(display_name: &str, requested_kind: MediaSourceKind) -> Option<&'static str> {
    let extension = display_name.rsplit_once('.')?.1.to_ascii_lowercase();
    match (extension.as_str(), requested_kind) {
        ("mp3", MediaSourceKind::Audio) => Some("audio/mpeg"),
        ("wav", MediaSourceKind::Audio) => Some("audio/wav"),
        ("flac", MediaSourceKind::Audio) => Some("audio/flac"),
        ("m4a" | "mp4", MediaSourceKind::Audio) => Some("audio/mp4"),
        ("aac", MediaSourceKind::Audio) => Some("audio/aac"),
        ("ogg" | "oga" | "opus", MediaSourceKind::Audio) => Some("audio/ogg"),
        ("mp4" | "m4v", MediaSourceKind::Video) => Some("video/mp4"),
        ("webm", MediaSourceKind::Video) => Some("video/webm"),
        ("ogv", MediaSourceKind::Video) => Some("video/ogg"),
        ("mov", MediaSourceKind::Video) => Some("video/quicktime"),
        ("mkv", MediaSourceKind::Video) => Some("video/x-matroska"),
        _ => None,
    }
}

pub(crate) fn managed_url(source_id: &str) -> String {
    if cfg!(windows) {
        format!("http://yichen-media.localhost/{source_id}")
    } else {
        format!("yichen-media://localhost/{source_id}")
    }
}

fn canonical_result(source_id: &str, source: &MediaLease) -> Result<CanonicalMediaOpen, ClientError> {
    let HeldMediaSource::Canonical(file) = &source.held else { return Err("media_source.reference_invalid".into()); };
    let result = MediaSourceOpenResult { source_id: source_id.into(), url: managed_url(source_id),
        content_fingerprint: Some(file.sha256().into()), display_name: file.display_name().into(), mime_type: source.mime_type.clone(),
        size_bytes: file.size_bytes(), expires_at_unix_ms: source.expires_at.load(Ordering::Acquire) };
    result.validate().map_err(|_| "media_source.response_invalid")?;
    Ok(CanonicalMediaOpen { source: result, resources_draining: file.resources_draining() })
}
