use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use yichen_files::media_range::parse_range;
use yichen_interconnect::client::unix_time_ms;

use super::{ComponentMediaSources, MediaLease, NATIVE_READ_BYTES, RENEW_WINDOW_MS, TTL_MS, increment_below};
use crate::component_projection::PortLease;

pub(super) const MAX_RESPONSE_BYTES: u64 = 4 * 1_048_576;
const MAX_GLOBAL_READS: usize = 16;
const MAX_SOURCE_READS: usize = 4;
static ACTIVE_READS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResponsePlan {
    pub status: u16,
    pub start: u64,
    pub length: u64,
    pub ranged: bool,
    pub head: bool,
}

pub(super) fn plan(head: bool, range: Option<&str>, total: u64) -> Result<ResponsePlan, ()> {
    if total == 0 { return Err(()); }
    if head { return Ok(ResponsePlan { status: 200, start: 0, length: total, ranged: false, head: true }); }
    let requested = parse_range(range, total)?;
    let (start, end, ranged) = match requested {
        None => (0, total.min(MAX_RESPONSE_BYTES) - 1, total > MAX_RESPONSE_BYTES),
        Some((start, end)) => (start, end.unwrap_or(total - 1).min(start.saturating_add(MAX_RESPONSE_BYTES - 1)), true),
    };
    Ok(ResponsePlan { status: if ranged { 206 } else { 200 }, start,
        length: end - start + 1, ranged, head: false })
}

pub(crate) struct ReadPermit {
    source: Arc<AtomicUsize>,
    global: &'static AtomicUsize,
}

impl ReadPermit {
    pub(crate) fn acquire_managed(source: &Arc<AtomicUsize>) -> Option<Self> {
        Self::acquire(source, &ACTIVE_READS)
    }

    pub(super) fn acquire(source: &Arc<AtomicUsize>, global: &'static AtomicUsize) -> Option<Self> {
        if !increment_below(global, MAX_GLOBAL_READS) { return None; }
        if !increment_below(source, MAX_SOURCE_READS) {
            global.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self { source: source.clone(), global })
    }
}

impl Drop for ReadPermit {
    fn drop(&mut self) {
        self.source.fetch_sub(1, Ordering::AcqRel);
        self.global.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(feature = "shell")]
pub(crate) struct MediaRead {
    port: Arc<PortLease>,
    source: Arc<MediaLease>,
    plan: ResponsePlan,
    _permit: ReadPermit,
}

#[cfg(feature = "shell")]
impl ComponentMediaSources {
    /// UI-thread admission is try-only and precedes queueing or allocating a body.
    pub(crate) fn admit_protocol(&self, port: Arc<PortLease>, request: &wry::http::Request<Vec<u8>>)
        -> Result<MediaRead, wry::http::Response<Vec<u8>>> {
        use wry::http::{Method, header};
        let current = port.try_current().map_err(|code| error(if code == "remote.control_busy" { 429 } else { 403 }))?;
        if !current || !self.live.load(Ordering::Acquire) { return Err(error(403)); }
        if request.method() != Method::GET && request.method() != Method::HEAD {
            return Err(wry::http::Response::builder().status(405).header(header::ALLOW, "GET, HEAD")
                .header(header::CONTENT_LENGTH, "0").header(header::CACHE_CONTROL, "no-store")
                .body(vec![]).expect("fixed media method response"));
        }
        let uri = request.uri();
        let source_id = managed_source_id(uri.scheme_str(), uri.authority().map(|authority| authority.as_str()),
            uri.path(), uri.query().is_some()).ok_or_else(|| error(404))?;
        if !request.body().is_empty() {
            return Err(error(404));
        }
        let source = self.sources.try_lock().map_err(|_| error(429))?
            .get(source_id).cloned().ok_or_else(|| error(404))?;
        let now = unix_time_ms().map_err(|_| error(503))?;
        if !source.live.load(Ordering::Acquire) || !source.owner_live.load(Ordering::Acquire)
            || source.expires_at.load(Ordering::Acquire) <= now
            || !source.port.upgrade().is_some_and(|original| Arc::ptr_eq(&original, &port))
        {
            return Err(error(404));
        }
        let head = request.method() == Method::HEAD;
        let range = if head { None } else {
            let ranges = request.headers().get_all(header::RANGE);
            let mut values = ranges.iter();
            let range = values.next();
            if values.next().is_some() { return Err(range_error(source.held.size_bytes())); }
            range.map(|value| value.to_str()).transpose().map_err(|_| range_error(source.held.size_bytes()))?
        };
        let plan = plan(head, range, source.held.size_bytes())
            .map_err(|_| range_error(source.held.size_bytes()))?;
        let permit = ReadPermit::acquire(&source.active_reads, &ACTIVE_READS).ok_or_else(|| error(429))?;
        if now.saturating_add(RENEW_WINDOW_MS) >= source.expires_at.load(Ordering::Acquire) {
            source.expires_at.store(now.checked_add(TTL_MS).ok_or_else(|| error(503))?, Ordering::Release);
        }
        Ok(MediaRead { port, source, plan, _permit: permit })
    }
}

#[cfg(feature = "shell")]
impl MediaRead {
    pub(crate) fn respond(self, responder: wry::RequestAsyncResponder) {
        responder.respond(self.response());
        // Retain source/global permits until Wry accepts or discards the native response.
        drop(self);
    }

    fn response(&self) -> wry::http::Response<Vec<u8>> {
        let source = &self.source;
        let read = || -> Result<Vec<u8>, yichen_interconnect::client::ClientError> {
            source.current(&self.port, unix_time_ms()?)?;
            let mut held = source.held.clone();
            held.authorize_read(None)?;
            held.validate()?;
            let mut body = vec![];
            if !self.plan.head {
                body.reserve(self.plan.length as usize);
                let mut read = 0;
                while read < self.plan.length {
                    source.current(&self.port, unix_time_ms()?)?;
                    let length = (self.plan.length - read).min(u64::from(NATIVE_READ_BYTES)) as u32;
                    let bytes = held.read_range(self.plan.start + read, length)?;
                    if bytes.len() != length as usize { return Err("media_source.reference_invalid".into()); }
                    body.extend_from_slice(&bytes);
                    read += u64::from(length);
                }
            }
            held.validate()?;
            source.current(&self.port, unix_time_ms()?)?;
            Ok(body)
        };
        let Ok(body) = read() else { return error(404); };
        let mut response = wry::http::Response::builder().status(self.plan.status)
            .header("Content-Type", &source.mime_type).header("Accept-Ranges", "bytes")
            .header("Content-Length", self.plan.length.to_string())
            .header("Cache-Control", "no-store").header("X-Content-Type-Options", "nosniff");
        if self.plan.ranged {
            response = response.header("Content-Range", format!("bytes {}-{}/{}", self.plan.start,
                self.plan.start + self.plan.length - 1, source.held.size_bytes()));
        }
        response.body(body).unwrap_or_else(|_| error(500))
    }
}

pub(super) fn managed_source_id<'a>(scheme: Option<&str>, authority: Option<&str>, path: &'a str, query: bool) -> Option<&'a str> {
    if query || !matches!((scheme, authority),
        (Some("http"), Some("yichen-media.localhost")) | (Some("yichen-media"), Some("localhost"))) {
        return None;
    }
    let source = path.strip_prefix('/')?;
    (!source.is_empty() && source.len() <= 128 && source.bytes().all(|byte|
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))).then_some(source)
}

#[cfg(feature = "shell")]
fn error(status: u16) -> wry::http::Response<Vec<u8>> {
    let mut response = wry::http::Response::builder().status(status)
        .header("Content-Length", "0").header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff");
    if status == 429 { response = response.header("Retry-After", "1"); }
    response.body(vec![]).expect("fixed managed media error headers")
}

#[cfg(feature = "shell")]
fn range_error(total: u64) -> wry::http::Response<Vec<u8>> {
    let mut response = error(416);
    response.headers_mut().insert("Content-Range", format!("bytes */{total}").parse().expect("numeric content range"));
    response.headers_mut().insert("Accept-Ranges", "bytes".parse().expect("fixed range unit"));
    response
}
