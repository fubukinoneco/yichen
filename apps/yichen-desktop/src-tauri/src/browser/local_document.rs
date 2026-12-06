//! Native-only admission and display leases for immutable local documents.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::browser_service::ConversationBrowserScope;
use crate::ipc;
use crate::mode::DesktopModeState;
use super::{BrowserContext, DesktopBrowserState, authenticated_browser_context, authenticated_context,
    chat_scoped::emit_chat_browser_changed};
use yichen_contracts::BrowserSurfaceActionResult;
use yichen_managed_sidecar::ManagedSidecarRuntimeWitness;

#[cfg(windows)]
pub(super) mod surface;
#[cfg(windows)]
pub(crate) mod beichen_files;
pub(crate) mod model;

pub(super) const DOCUMENT_PREFIX: &str = "chat-browser-document-";
pub(super) const INVALID: &str = "browser.document_manifest_invalid";
pub(super) const DENIED: &str = "browser.document_scope_denied";
pub(super) const GONE: &str = "browser.document_intent_unavailable";
pub(super) const UNAVAILABLE: &str = "browser.document_isolation_unavailable";
const COMMIT_UNCONFIRMED: &str = "browser.document_commit_unconfirmed";
const CAPACITY: &str = "browser.document_capacity";
const MAX_PENDING: usize = 10;
const MAX_RECEIPTS: usize = 80;
const MAX_PER_SCOPE: usize = 2;
const OFFER_TTL: Duration = Duration::from_secs(120);
pub(super) const DISPLAY_TTL: Duration = Duration::from_secs(300);
const RECEIPT_TTL: Duration = Duration::from_secs(600);
const MAX_RESOURCES: usize = 24;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_HTML: usize = 256 * 1024;

pub(crate) fn can_accept_document(app: &AppHandle) -> Result<bool, &'static str> {
    let _ = context(app)?;
    Ok(runtime_candidate(app))
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkbenchDocumentScope {
    pub(crate) project_id: String,
    pub(crate) conversation_id: String,
    pub(crate) owner_epoch: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileWire {
    name: String,
    object_id: String,
    sha256: String,
    bytes_base64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkbenchDocumentOffer {
    pub(crate) scope: WorkbenchDocumentScope,
    pub(crate) operation_id: String,
    pub(crate) grant_ref: String,
    pub(crate) source_turn_id: String,
    top: FileWire,
    resources: Vec<FileWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkbenchOfferLookup {
    pub(crate) scope: WorkbenchDocumentScope,
    pub(crate) operation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkbenchDocumentRevoke {
    pub(crate) scope: WorkbenchDocumentScope,
    pub(crate) grant_ref: String,
}

#[derive(Deserialize)]
#[serde(tag = "authority", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DocumentTarget {
    Workbench(WorkbenchDocumentScope),
    Native,
}

pub(crate) fn workbench_scope(identity: &AuthenticatedInterconnectScope, scope: &WorkbenchDocumentScope)
    -> Result<ConversationBrowserScope, &'static str> {
    ConversationBrowserScope::from_authenticated(identity, &scope.project_id, &scope.conversation_id, scope.owner_epoch)
}

pub(crate) fn context(app: &AppHandle) -> Result<BrowserContext, &'static str> {
    authenticated_context(authenticated_browser_context(&app.state::<DesktopIdentityState>())?,
        app.state::<DesktopModeState>().personal_browser_available()?)
}

fn runtime_candidate(app: &AppHandle) -> bool {
    #[cfg(windows)]
    {
        use yichen_webview_native::runtime;
        let Some(selected) = app.try_state::<crate::webview2::SelectedRuntime>() else { return false; };
        yichen_webview_native::local_document_runtime_candidate()
            && runtime::selection_policy().is_ok_and(|(mode, version)| {
                selected.version == version && match selected.bundled_runtime() {
                    Some(bundle) => mode != "system_registered" && bundle.version() == version,
                    None => mode == "system_registered",
                }
            })
    }
    #[cfg(not(windows))] { let _ = app; false }
}

pub(crate) fn offer_workbench(app: &AppHandle, identity: &AuthenticatedInterconnectScope,
    witness: &ManagedSidecarRuntimeWitness, offer: WorkbenchDocumentOffer) -> Result<OfferReceipt, &'static str> {
    let scope = workbench_scope(identity, &offer.scope)?;
    let operation = offer.operation_id.clone();
    let grant = offer.grant_ref.clone();
    let source_turn = offer.source_turn_id.clone();
    if !hex_id(&source_turn, 32) { return Err(INVALID); }
    let browser = app.state::<DesktopBrowserState>();
    let owner = context(app)?;
    if !witness.is_current() { return Err(DENIED); }
    scope.check_live(&app.state::<DesktopIdentityState>())?;
    let doc = Document::workbench(offer)?;
    scope.check_live(&app.state::<DesktopIdentityState>())?;
    let result = browser.with_scope(owner, |state| {
        if !witness.is_current() { return Err(DENIED); }
        state.document_offers.offer(scope, operation, Some(grant), doc, Some(source_turn),
            Some(witness.clone()), false, runtime_candidate(app), Instant::now())
    })??;
    emit_chat_browser_changed(app);
    Ok(result)
}

pub(crate) fn lookup_workbench(app: &AppHandle, identity: &AuthenticatedInterconnectScope,
    request: WorkbenchOfferLookup) -> Result<Option<OfferReceipt>, &'static str> {
    let scope = workbench_scope(identity, &request.scope)?;
    scope.check_live(&app.state::<DesktopIdentityState>())?;
    let context = context(app)?;
    let browser = app.state::<DesktopBrowserState>();
    let state = browser.inner.lock().map_err(|_| "browser.state_unavailable")?;
    if state.owner.as_ref() != Some(&context) { return Ok(None); }
    state.document_offers.lookup(&scope, &request.operation_id, Instant::now())
}

pub(crate) fn revoke_workbench(app: &AppHandle, identity: &AuthenticatedInterconnectScope,
    scope: &WorkbenchDocumentScope, grant: Option<&str>) -> Result<(), &'static str> {
    let scope = workbench_scope(identity, scope)?;
    let browser = app.state::<DesktopBrowserState>();
    let ids = {
        let mut state = browser.inner.lock().map_err(|_| "browser.state_unavailable")?;
        state.document_offers.revoke(&scope, grant)
    };
    #[cfg(windows)]
    let failure = ids.iter().filter_map(|id| browser.retire_document_tab(app, id).err()).fold(None,
        |first, next| first.or(Some(next)));
    if !ids.is_empty() { emit_chat_browser_changed(app); }
    #[cfg(windows)]
    if let Some(failure) = failure { return Err(failure); }
    Ok(())
}

impl DesktopBrowserState {
    pub(super) fn sync_document_surface(&self, app: &AppHandle, id: &str, token: u64)
        -> Result<BrowserSurfaceActionResult, &'static str> {
        #[cfg(windows)]
        return self.on_document_ui(app, id, move |app, id| {
            app.state::<DesktopBrowserState>().present_document(app, id, Some(token))
        });
        #[cfg(not(windows))]
        { let _ = (app, id, token); Err(UNAVAILABLE) }
    }

    #[cfg(windows)]
    pub(super) fn apply_document_current_presentation(&self, app: &AppHandle, id: &str)
        -> Result<(), &'static str> {
        self.present_document(app, id, None).map(|_| ())
    }

    #[cfg(windows)]
    fn present_document(&self, app: &AppHandle, id: &str, expected: Option<u64>)
        -> Result<BrowserSurfaceActionResult, &'static str> {
        let (lease, layout) = {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            let lease = state.document_offers.lease(id).ok_or(GONE)?;
            let layout = state.surface_presentations.get(id).filter(|layout|
                expected.is_none_or(|token| layout.token == token)).cloned().ok_or(GONE)?;
            (lease, layout)
        };
        let result = surface::present_on_ui(app, id, Arc::clone(&lease), &layout,
            || self.surface_clip_disposition(id, layout.token));
        if result.is_err() && (!lease.live()
            || self.surface_clip_disposition(id, layout.token) != super::SurfaceClipDisposition::Stale) {
            let _ = self.retire_document_tab(app, id);
            emit_chat_browser_changed(app);
        }
        result
    }

    pub(super) fn hide_document_surface(&self, app: &AppHandle, id: &str) -> Result<(), &'static str> {
        #[cfg(windows)]
        return self.on_document_ui(app, id, |_, id| surface::hide_on_ui(id));
        #[cfg(not(windows))]
        { let _ = (app, id); Ok(()) }
    }

    pub(super) fn close_document_surface(&self, app: &AppHandle, id: &str) -> Result<(), &'static str> {
        #[cfg(windows)]
        return self.on_document_ui(app, id, |app, id| {
            surface::retire_on_ui(id)?;
            surface::after_close(app);
            Ok(())
        });
        #[cfg(not(windows))]
        { let _ = (app, id); Ok(()) }
    }

    pub(super) fn focus_document_surface(&self, app: &AppHandle, id: &str) -> Result<(), &'static str> {
        #[cfg(windows)]
        return self.on_document_ui(app, id, |app, id| {
            let state = app.state::<DesktopBrowserState>();
            let token = state.inner.lock().ok().and_then(|state|
                state.surface_presentations.get(id).map(|layout| layout.token)).ok_or(GONE)?;
            if state.surface_clip_disposition(id, token) != super::SurfaceClipDisposition::Show { return Err(GONE); }
            surface::focus_on_ui(app, id)
        });
        #[cfg(not(windows))]
        { let _ = (app, id); Err(UNAVAILABLE) }
    }

    #[cfg(windows)]
    fn on_document_ui<T: Send + 'static>(&self, app: &AppHandle, id: &str,
        run: impl FnOnce(&AppHandle, &str) -> Result<T, &'static str> + Send + 'static)
        -> Result<T, &'static str> {
        if std::thread::current().id() == self.ui_thread { return run(app, id); }
        let owned_app = app.clone();
        let id = id.to_owned();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        app.run_on_main_thread(move || { let _ = send.send(run(&owned_app, &id)); }).map_err(|_| UNAVAILABLE)?;
        receive.recv_timeout(Duration::from_secs(8)).map_err(|_| UNAVAILABLE)?
    }

    pub(super) fn expire_document(&self, app: &AppHandle, id: String, lease: Arc<DocumentLease>) {
        let app = app.clone();
        let lease: Weak<DocumentLease> = Arc::downgrade(&lease);
        tauri::async_runtime::spawn(async move {
            let Some(expires) = lease.upgrade().map(|lease| lease.expires) else { return; };
            tokio::time::sleep_until(expires.into()).await;
            if lease.upgrade().is_none() { return; }
            let _ = app.state::<DesktopBrowserState>().retire_document_tab(&app, &id);
            emit_chat_browser_changed(&app);
        });
    }

    pub(super) fn retire_document_tab(&self, app: &AppHandle, id: &str) -> Result<(), &'static str> {
        let lease = {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            state.document_offers.lease(id)
        };
        let Some(lease) = lease else { return Ok(()); };
        lease.retire();
        self.close_document_surface(app, id)?;
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        if state.document_offers.lease(id).is_some_and(|current| Arc::ptr_eq(&current, &lease)) {
            state.forget_chat_tab(id);
        }
        Ok(())
    }
}

pub(super) fn is_document(id: &str) -> bool { id.starts_with(DOCUMENT_PREFIX) }

pub(super) fn hex_id(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn file_type(name: &str, top: bool) -> Result<&'static str, &'static str> {
    let Some((stem, extension)) = name.rsplit_once('.') else { return Err(INVALID); };
    let head = stem.split('.').next().unwrap_or_default().to_ascii_uppercase();
    if name.len() > 133 || stem.is_empty() || name.contains("..")
        || !name.as_bytes()[0].is_ascii_alphanumeric() && name.as_bytes()[0] != b'_'
        || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        || matches!(head.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || head.len() == 4 && (head.starts_with("COM") || head.starts_with("LPT"))
            && (b'1'..=b'9').contains(&head.as_bytes()[3])
    { return Err(INVALID); }
    match (top, extension.to_ascii_lowercase().as_str()) {
        (true, "html" | "htm") => Ok("text/html; charset=utf-8"),
        (false, "css") => Ok("text/css; charset=utf-8"),
        (false, "js") => Ok("text/javascript; charset=utf-8"),
        (false, "png") => Ok("image/png"),
        (false, "jpg" | "jpeg") => Ok("image/jpeg"),
        (false, "webp") => Ok("image/webp"),
        _ => Err(INVALID),
    }
}

pub(super) struct Part {
    pub(super) name: String,
    pub(super) mime: &'static str,
    pub(super) bytes: Arc<[u8]>,
}

pub(super) struct Document {
    pub(super) display_name: String,
    pub(super) parts: Vec<Part>,
    fingerprint: [u8; 32],
}

impl Document {
    pub(super) fn workbench(offer: WorkbenchDocumentOffer) -> Result<Self, &'static str> {
        if offer.resources.len() > MAX_RESOURCES { return Err(INVALID); }
        Self::parts(std::iter::once(offer.top).chain(offer.resources).map(|wire| {
            if wire.bytes_base64.len() > (MAX_BYTES.div_ceil(3) * 4) { return Err(INVALID); }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(wire.bytes_base64.as_bytes()).map_err(|_| INVALID)?;
            if !hex_id(&wire.object_id, 64) || !hex_id(&wire.sha256, 64)
                || format!("{:x}", Sha256::digest(&bytes)) != wire.sha256
            { return Err(INVALID); }
            Ok((wire.name, bytes, wire.object_id))
        }))
    }

    fn parts(rows: impl IntoIterator<Item = Result<(String, Vec<u8>, String), &'static str>>)
        -> Result<Self, &'static str> {
        let mut parts = Vec::new();
        let mut seen = BTreeSet::new();
        let mut remaining = MAX_BYTES;
        let mut fingerprint = Sha256::new();
        for row in rows {
            if parts.len() > MAX_RESOURCES { return Err(INVALID); }
            let (name, bytes, object_id) = row?;
            let top = parts.is_empty();
            let mime = file_type(&name, top)?;
            if bytes.len() > remaining || top && bytes.len() > MAX_HTML
                || !seen.insert(name.to_ascii_lowercase()) { return Err(INVALID); }
            if mime.starts_with("text/") {
                if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() { return Err(INVALID); }
            } else {
                validate_raster(mime, &bytes)?;
            }
            remaining -= bytes.len();
            fingerprint.update((name.len() as u64).to_le_bytes());
            fingerprint.update(name.as_bytes());
            fingerprint.update(object_id.as_bytes());
            fingerprint.update(Sha256::digest(&bytes));
            parts.push(Part { name, mime, bytes: bytes.into() });
        }
        let display_name = parts.first().ok_or(INVALID)?.name.clone();
        Ok(Self { parts, display_name, fingerprint: fingerprint.finalize().into() })
    }
}

fn validate_raster(mime: &str, bytes: &[u8]) -> Result<(), &'static str> {
    use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
    use std::io::Cursor;

    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::WebP,
        _ => return Err(INVALID),
    };
    // Avoid active SVG and unbounded expansion under the existing byte cap.
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|_| INVALID)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || width > 2048 || height > 2048
        || decoder.total_bytes() > 16 * 1024 * 1024 { return Err(INVALID); }
    if format == ImageFormat::WebP && bytes.windows(4).any(|part| part == b"ANIM" || part == b"ANMF") {
        return Err(INVALID);
    }
    if format == ImageFormat::Png && bytes.windows(4).any(|part| part == b"acTL") {
        return Err(INVALID);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DocumentStatus { Pending, Opened, Unavailable }

#[derive(Clone, Serialize)]
pub(crate) struct OfferReceipt {
    pub(super) intent_id: String,
    pub(super) status: DocumentStatus,
}

#[derive(Clone, Serialize)]
pub(super) struct DocumentOfferView {
    #[serde(flatten)]
    pub(super) receipt: OfferReceipt,
    pub(super) display_name: String,
    pub(super) browser_instance_id: Option<String>,
}

pub(super) struct DocumentLease {
    pub(super) document: Arc<Document>,
    pub(super) scope: ConversationBrowserScope,
    pub(super) expires: Instant,
    witness: Option<ManagedSidecarRuntimeWitness>,
    active: AtomicBool,
}

impl DocumentLease {
    pub(super) fn live(&self) -> bool {
        self.active.load(Ordering::Acquire) && Instant::now() < self.expires
            && self.witness.as_ref().is_none_or(ManagedSidecarRuntimeWitness::is_current)
    }
    pub(super) fn retire(&self) { self.active.store(false, Ordering::Release); }
}

struct Offer {
    scope: ConversationBrowserScope,
    operation_id: String,
    grant: Option<String>,
    intent_id: String,
    display_name: String,
    fingerprint: [u8; 32],
    expires: Instant,
    stage: bool,
    source_run: Option<String>,
    witness: Option<ManagedSidecarRuntimeWitness>,
    pending: Option<Arc<Document>>,
    opened: Option<(String, Arc<DocumentLease>)>,
}

impl Offer {
    fn status(&self, now: Instant) -> DocumentStatus {
        if self.opened.as_ref().is_some_and(|(_, lease)| lease.live()) { DocumentStatus::Opened }
        else if self.pending.is_some() && now < self.expires && self.current() { DocumentStatus::Pending }
        else { DocumentStatus::Unavailable }
    }

    fn current(&self) -> bool {
        self.witness.as_ref().is_none_or(ManagedSidecarRuntimeWitness::is_current)
    }

    fn receipt(&self, now: Instant) -> OfferReceipt {
        OfferReceipt { intent_id: self.intent_id.clone(), status: self.status(now) }
    }

    fn revoke(&mut self) {
        self.pending = None;
        if let Some((_, lease)) = &self.opened { lease.retire(); }
    }
}

#[derive(Default)]
pub(super) struct DocumentOffers {
    rows: BTreeMap<String, Offer>,
}

impl DocumentOffers {
    fn prune(&mut self, now: Instant) {
        for row in self.rows.values_mut() {
            if row.expires <= now || !row.current() { row.pending = None; }
        }
        self.rows.retain(|_, row| row.opened.is_some() || row.expires + RECEIPT_TTL > now);
    }

    fn original(&self, scope: &ConversationBrowserScope, operation_id: &str, now: Instant)
        -> Result<Option<&Offer>, &'static str> {
        if !hex_id(operation_id, 32) { return Err(INVALID); }
        Ok(self.rows.values().find(|row| &row.scope == scope && row.operation_id == operation_id
            && (row.opened.is_some() || row.expires + RECEIPT_TTL > now)))
    }

    pub(super) fn lookup(&self, scope: &ConversationBrowserScope, operation_id: &str, now: Instant)
        -> Result<Option<OfferReceipt>, &'static str> {
        Ok(self.original(scope, operation_id, now)?.map(|row| row.receipt(now)))
    }

    fn beichen_receipt(&self, scope: &ConversationBrowserScope, source_run: &str, operation_id: &str, now: Instant)
        -> Result<Option<OfferReceipt>, &'static str> {
        let Some(row) = self.original(scope, operation_id, now)? else { return Ok(None); };
        if row.source_run.as_deref() != Some(source_run) { return Err(DENIED); }
        // The caller would start capture on absence or report delivery on pending.
        // A staged offer is neither missing nor published.
        if row.stage { return Err(COMMIT_UNCONFIRMED); }
        Ok(Some(row.receipt(now)))
    }

    fn require_new_beichen_stage(&self, scope: &ConversationBrowserScope, source_run: &str, operation_id: &str,
        now: Instant) -> Result<(), &'static str> {
        if self.beichen_receipt(scope, source_run, operation_id, now)?.is_some() { return Err(COMMIT_UNCONFIRMED); }
        Ok(())
    }

    pub(super) fn offer(&mut self, scope: ConversationBrowserScope, operation_id: String,
        grant: Option<String>, doc: Document, source_run: Option<String>,
        witness: Option<ManagedSidecarRuntimeWitness>, stage: bool, supported: bool, now: Instant)
        -> Result<OfferReceipt, &'static str> {
        if !hex_id(&operation_id, 32) || grant.as_deref().is_some_and(|id| !hex_id(id, 32)) {
            return Err(INVALID);
        }
        self.prune(now);
        if let Some(existing) = self.rows.values().find(|row| row.scope == scope && row.operation_id == operation_id) {
            if existing.fingerprint != doc.fingerprint || existing.grant != grant
                || existing.source_run != source_run { return Err(INVALID); }
            return Ok(existing.receipt(now));
        }
        if self.rows.len() >= MAX_RECEIPTS { return Err(CAPACITY); }
        let pending = self.rows.values().filter(|row| row.pending.is_some());
        if supported && (pending.clone().count() >= MAX_PENDING
            || pending.filter(|row| row.scope == scope).count() >= MAX_PER_SCOPE) { return Err(CAPACITY); }
        let intent_id = ipc::random_hex(16)?;
        if self.rows.contains_key(&intent_id) { return Err(CAPACITY); }
        let offer = Offer { scope, operation_id, grant, intent_id: intent_id.clone(),
            display_name: doc.display_name.clone(), fingerprint: doc.fingerprint,
            expires: now + OFFER_TTL, stage, source_run, witness,
            pending: supported.then(|| Arc::new(doc)), opened: None };
        let receipt = offer.receipt(now);
        self.rows.insert(intent_id, offer);
        Ok(receipt)
    }

    pub(super) fn commit(&mut self, scope: &ConversationBrowserScope, source_run: &str, intent_id: &str, now: Instant)
        -> Result<OfferReceipt, &'static str> {
        let row = self.rows.get_mut(intent_id).ok_or(GONE)?;
        if &row.scope != scope || row.source_run.as_deref() != Some(source_run) { return Err(GONE); }
        row.stage = false;
        Ok(row.receipt(now))
    }

    pub(super) fn list(&self, scope: &ConversationBrowserScope, now: Instant) -> Vec<DocumentOfferView> {
        let mut rows = self.rows.values().filter(|row| &row.scope == scope && !row.stage
            && row.expires + RECEIPT_TTL > now).collect::<Vec<_>>();
        rows.sort_unstable_by_key(|row| row.expires);
        rows.into_iter()
            .map(|row| DocumentOfferView { receipt: row.receipt(now), display_name: row.display_name.clone(),
                browser_instance_id: row.opened.as_ref().filter(|(_, lease)| lease.live()).map(|(id, _)| id.clone()) })
            .collect()
    }

    pub(super) fn native_scope(&self, viewer: &crate::browser_service::ConversationBrowserViewer)
        -> Option<ConversationBrowserScope> {
        self.rows.values().filter(|row| !row.stage && row.scope.native_session_matches(viewer))
            .max_by_key(|row| row.expires).map(|row| row.scope.clone())
    }

    pub(super) fn lease(&self, id: &str) -> Option<Arc<DocumentLease>> {
        self.rows.values().find_map(|row| row.opened.as_ref()
            .filter(|(tab, _)| tab == id).map(|(_, lease)| Arc::clone(lease)))
    }

    pub(super) fn model_lease(&self, scope: &ConversationBrowserScope, intent_id: &str, source_run: &str)
        -> Result<(String, Arc<DocumentLease>), &'static str> {
        let row = self.rows.get(intent_id).filter(|row| &row.scope == scope && !row.stage
            && row.source_run.as_deref() == Some(source_run)).ok_or(DENIED)?;
        row.opened.as_ref().filter(|(_, lease)| lease.live())
            .map(|(id, lease)| (id.clone(), Arc::clone(lease))).ok_or(GONE)
    }

    pub(super) fn existing_tab(&self, scope: &ConversationBrowserScope, intent_id: &str)
        -> Result<Option<String>, &'static str> {
        let row = self.rows.get(intent_id).filter(|row| &row.scope == scope && !row.stage).ok_or(GONE)?;
        if let Some((id, lease)) = &row.opened {
            return if lease.live() { Ok(Some(id.clone())) } else { Err(GONE) };
        }
        if row.pending.is_none() || !row.current() || row.expires <= Instant::now() { return Err(GONE); }
        Ok(None)
    }

    pub(super) fn open(&mut self, intent_id: &str, id: String) -> Result<Arc<DocumentLease>, &'static str> {
        let row = self.rows.get_mut(intent_id).ok_or(GONE)?;
        if row.stage || !row.current() || Instant::now() >= row.expires { return Err(GONE); }
        let document = row.pending.take().ok_or(GONE)?;
        let lease = Arc::new(DocumentLease { document, scope: row.scope.clone(),
            expires: Instant::now() + DISPLAY_TTL, active: AtomicBool::new(true), witness: row.witness.clone() });
        row.opened = Some((id, lease.clone()));
        Ok(lease)
    }

    pub(super) fn display_name(&self, intent_id: &str) -> Option<&str> {
        self.rows.get(intent_id).map(|row| row.display_name.as_str())
    }

    pub(super) fn release(&mut self, id: &str) {
        for row in self.rows.values_mut() {
            if row.opened.as_ref().is_some_and(|(opened, _)| opened == id) {
                if let Some((_, lease)) = row.opened.take() { lease.retire(); }
                break;
            }
        }
    }

    pub(super) fn revoke(&mut self, scope: &ConversationBrowserScope, grant: Option<&str>) -> Vec<String> {
        let mut opened = Vec::new();
        for row in self.rows.values_mut().filter(|row| &row.scope == scope
            && grant.is_none_or(|grant| row.grant.as_deref() == Some(grant))) {
            row.revoke();
            if let Some((id, _)) = &row.opened { opened.push(id.clone()); }
        }
        opened
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_service::test_native_beichen_scope;

    fn document(bytes: &[u8]) -> Document {
        Document::parts([Ok(("report.html".into(), bytes.to_vec(), "owner-file".into()))]).unwrap()
    }

    #[test]
    fn document_manifest_never_maps_unknown_or_active_resource_types() {
        assert!(file_type("report.html", true).is_ok());
        for name in ["../private.js", "%2E%2E.js", "CON.js", "style.css:secret", "picture.svg", "nested/app.js"] {
            assert_eq!(file_type(name, false), Err(INVALID), "{name}");
        }
        let duplicate = Document::parts([
            Ok(("index.html".into(), b"<p>test".to_vec(), "1".into())),
            Ok(("app.js".into(), b"const x=1".to_vec(), "2".into())),
            Ok(("APP.js".into(), b"const y=1".to_vec(), "3".into())),
        ]);
        assert!(duplicate.is_err());
    }

    #[test]
    fn beichen_readback_does_not_publish_or_recapture_an_uncommitted_stage() {
        let scope = test_native_beichen_scope("261113134256", 1);
        let mut offers = DocumentOffers::default();
        let operation = "2".repeat(32);
        let now = Instant::now();
        assert!(offers.beichen_receipt(&scope, "run-a", &operation, now).unwrap().is_none());
        assert!(offers.require_new_beichen_stage(&scope, "run-a", &operation, now).is_ok());
        let stage = offers.offer(scope.clone(), operation.clone(), None, document(b"<p>test"),
            Some("run-a".into()), None, true, true, now).unwrap();
        assert_eq!(stage.status, DocumentStatus::Pending);
        assert_eq!(offers.beichen_receipt(&scope, "run-a", &operation, now).err(), Some(COMMIT_UNCONFIRMED));
        assert_eq!(offers.require_new_beichen_stage(&scope, "run-a", &operation, now), Err(COMMIT_UNCONFIRMED));
        assert_eq!(offers.beichen_receipt(&scope, "run-b", &operation, now).err(), Some(DENIED));
        assert_eq!(offers.require_new_beichen_stage(&scope, "run-b", &operation, now), Err(DENIED));
        assert!(offers.list(&scope, now).is_empty());
        assert!(offers.existing_tab(&scope, &stage.intent_id).is_err());
        assert_eq!(offers.rows.len(), 1);
    }

    #[test]
    fn beichen_published_readback_requires_the_original_run_and_preserves_expiry() {
        let scope = test_native_beichen_scope("261113134256", 1);
        let foreign = test_native_beichen_scope("261113134257", 1);
        let mut offers = DocumentOffers::default();
        let operation = "3".repeat(32);
        let now = Instant::now();
        let stage = offers.offer(scope.clone(), operation.clone(), None, document(b"<p>test"),
            Some("run-a".into()), None, true, true, now).unwrap();
        offers.commit(&scope, "run-a", &stage.intent_id, now).unwrap();
        let receipt = offers.beichen_receipt(&scope, "run-a", &operation, now).unwrap().unwrap();
        assert_eq!(receipt.intent_id, stage.intent_id);
        assert_eq!(receipt.status, DocumentStatus::Pending);
        assert_eq!(offers.beichen_receipt(&scope, "run-b", &operation, now).err(), Some(DENIED));
        assert!(offers.beichen_receipt(&foreign, "run-a", &operation, now).unwrap().is_none());
        assert_eq!(offers.require_new_beichen_stage(&scope, "run-a", &operation, now), Err(COMMIT_UNCONFIRMED));
        let expired = offers.beichen_receipt(&scope, "run-a", &operation, now + OFFER_TTL).unwrap().unwrap();
        assert_eq!(expired.intent_id, stage.intent_id);
        assert_eq!(expired.status, DocumentStatus::Unavailable);
        assert_eq!(offers.rows.len(), 1);
    }

    #[test]
    fn staged_offer_is_not_visible_and_one_intent_has_one_tab() {
        let scope = test_native_beichen_scope("261113134256", 1);
        let foreign = test_native_beichen_scope("261113134257", 1);
        let mut offers = DocumentOffers::default();
        let now = Instant::now();
        let operation = "1".repeat(32);
        let first = offers.offer(scope.clone(), operation.clone(), None, document(b"<p>generated"),
            Some("run-a".into()), None, true, true, now).unwrap();
        let id = first.intent_id.as_str();
        assert!(offers.list(&scope, now).is_empty());
        assert!(offers.open(id, "not-a-tab".into()).is_err());
        assert!(offers.commit(&scope, "other-run", id, now).is_err());
        offers.commit(&scope, "run-a", id, now).unwrap();
        assert!(offers.list(&foreign, now).is_empty());
        assert!(offers.existing_tab(&foreign, id).is_err());
        assert!(offers.offer(scope.clone(), operation.clone(), None, document(b"<p>different"),
            Some("run-a".into()), None, true, true, now).is_err());
        assert_eq!(offers.lookup(&scope, &operation, now).unwrap().unwrap().intent_id, id);
        assert_eq!(offers.list(&scope, now).len(), 1);
        assert!(offers.existing_tab(&scope, id).unwrap().is_none());
        let opened = offers.open(id, "native-tab".into()).unwrap();
        assert!(offers.open(id, "duplicate".into()).is_err());
        assert_eq!(offers.existing_tab(&scope, id).unwrap().as_deref(), Some("native-tab"));
        assert!(opened.live());
        assert!(offers.model_lease(&foreign, id, "run-a").is_err());
        assert!(offers.model_lease(&scope, id, "other-run").is_err());
        assert!(Arc::ptr_eq(&offers.model_lease(&scope, id, "run-a").unwrap().1, &opened));
        offers.release("native-tab");
        assert!(!opened.live());
        assert_eq!(offers.list(&scope, now)[0].receipt.status, DocumentStatus::Unavailable);
    }
}
