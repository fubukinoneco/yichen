use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use tauri::{AppHandle, LogicalSize, Webview};
use yichen_contracts::BrowserServiceDisposition;

use super::scripts;
pub(crate) use super::scripts::{
    BackendActionResult, BackendChallengeSignal, BackendDomSource, BackendFindResult,
    BackendObservation, BackendPageMeta, BackendSemanticNode,
};
use super::surface::BrowserAutomationSurfaces;
use crate::browser_financial_policy::require_nonfinancial_url;
use crate::ipc;

const EVALUATION_TIMEOUT: Duration = Duration::from_secs(5);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_OBSERVATION_NODES: u16 = 128;
const MAX_OBSERVATION_TEXT_BYTES: u32 = 65_536;
const MAX_FIND_MATCHES: u16 = 128;
const MAX_FIND_TEXT_BYTES: usize = 4_096;
const MAX_INPUT_TEXT_BYTES: usize = 16_384;
const MAX_SELECT_VALUE_BYTES: usize = 2_048;
const MAX_CAPTURE_BYTES: u64 = 32 * 1_024 * 1_024;
const MAX_DOM_SOURCE_BYTES: usize = 65_536;
const MAX_CAPTURE_EDGE_PX: u32 = 32_768;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BrowserBackendError {
    InvalidInput,
    SurfaceUnavailable,
    DocumentNotReady,
    FinancialPolicyDenied,
    EvaluationStartFailed,
    EvaluationTimeout,
    EvaluationResultUnavailable,
    EvaluationResultInvalid,
    ScriptRejected(String),
    StaleDocument,
    ViewportUpdateFailed,
    ZoomUpdateFailed,
    CaptureStorageUnavailable,
    CaptureStartFailed,
    CaptureTimeout,
    CaptureFailed,
    CaptureTooLarge,
    DispatchBlocked(BrowserServiceDisposition),
    EffectUnconfirmed,
    #[cfg(not(windows))]
    UnsupportedPlatform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackendFindQuery {
    pub text: String,
    pub semantic_role: Option<String>,
    pub exact: bool,
    pub maximum_matches: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackendKey {
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
}

impl BackendKey {
    const fn as_javascript_key(self) -> &'static str {
        match self {
            Self::Enter => "Enter",
            Self::Escape => "Escape",
            Self::Tab => "Tab",
            Self::Backspace => "Backspace",
            Self::Delete => "Delete",
            Self::Home => "Home",
            Self::End => "End",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::ArrowUp => "ArrowUp",
            Self::ArrowDown => "ArrowDown",
            Self::ArrowLeft => "ArrowLeft",
            Self::ArrowRight => "ArrowRight",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendAction {
    Click {
        element_id: String,
    },
    Type {
        element_id: String,
        text: String,
        replace_existing: bool,
    },
    Select {
        element_id: String,
        value: String,
    },
    Scroll {
        delta_x_px: i32,
        delta_y_px: i32,
    },
    Press {
        key: BackendKey,
    },
    SetZoom {
        zoom_percent: u16,
    },
    SetViewport {
        width_px: u32,
        height_px: u32,
        zoom_percent: u16,
    },
    ClickPoint {
        point: BackendVisualPoint,
    },
    TypeAtPoint {
        point: BackendVisualPoint,
        text: String,
        replace_existing: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BackendVisualPoint {
    pub x_px: u32,
    pub y_px: u32,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub device_scale_milli: u32,
    pub scroll_x_px: i32,
    pub scroll_y_px: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackendCapture {
    pub page: BackendPageMeta,
    pub png_bytes: Vec<u8>,
    pub width_px: u32,
    pub height_px: u32,
}

pub(crate) async fn dom_source_fragment(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    document_token: &str,
) -> Result<BackendDomSource, BrowserBackendError> {
    validate_document_token(document_token)?;
    let webview = surface(app, surfaces, browser_instance_id)?;
    let source: BackendDomSource = evaluate(
        &webview,
        scripts::dom_source_script(document_token, MAX_DOM_SOURCE_BYTES as u32),
    )
    .await?;
    validate_page_meta(&source.page)?;
    require_document(&source.page, document_token)?;
    if source.html.is_empty() || source.html.len() > MAX_DOM_SOURCE_BYTES {
        return Err(BrowserBackendError::EvaluationResultInvalid);
    }
    Ok(source)
}

pub(crate) async fn page_meta(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
) -> Result<BackendPageMeta, BrowserBackendError> {
    let webview = surface(app, surfaces, browser_instance_id)?;
    let meta = evaluate(&webview, scripts::meta_script()).await?;
    validate_page_meta(&meta)?;
    Ok(meta)
}

pub(crate) async fn challenge_signal(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    document_token: &str,
) -> Result<BackendChallengeSignal, BrowserBackendError> {
    validate_document_token(document_token)?;
    let webview = surface(app, surfaces, browser_instance_id)?;
    let signal: BackendChallengeSignal =
        evaluate(&webview, scripts::challenge_signal_script(document_token)).await?;
    validate_page_meta(&signal.page)?;
    require_document(&signal.page, document_token)?;
    Ok(signal)
}

pub(crate) async fn observe(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    maximum_nodes: u16,
    maximum_text_bytes: u32,
) -> Result<BackendObservation, BrowserBackendError> {
    if maximum_nodes == 0
        || maximum_nodes > MAX_OBSERVATION_NODES
        || maximum_text_bytes == 0
        || maximum_text_bytes > MAX_OBSERVATION_TEXT_BYTES
    {
        return Err(BrowserBackendError::InvalidInput);
    }
    let maximum_text_chars = (maximum_text_bytes / 4).max(1);
    let webview = surface(app, surfaces, browser_instance_id)?;
    let observation: BackendObservation = evaluate(
        &webview,
        scripts::observe_script(maximum_nodes, maximum_text_chars),
    )
    .await?;
    validate_page_meta(&observation.page)?;
    if observation.nodes.len() > usize::from(maximum_nodes)
        || observation.visible_text.len() > maximum_text_bytes as usize
        || observation
            .nodes
            .iter()
            .any(|node| !valid_semantic_node(node))
    {
        return Err(BrowserBackendError::EvaluationResultInvalid);
    }
    Ok(observation)
}

pub(crate) async fn find(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    document_token: &str,
    query: &BackendFindQuery,
) -> Result<BackendFindResult, BrowserBackendError> {
    validate_document_token(document_token)?;
    validate_find_query(query)?;
    let webview = surface(app, surfaces, browser_instance_id)?;
    let result: BackendFindResult = evaluate(
        &webview,
        scripts::find_script(
            document_token,
            &query.text,
            query.semantic_role.as_deref(),
            query.exact,
            query.maximum_matches,
        ),
    )
    .await?;
    validate_page_meta(&result.page)?;
    require_document(&result.page, document_token)?;
    if result.element_ids.len() > usize::from(query.maximum_matches)
        || result
            .element_ids
            .iter()
            .any(|element_id| !valid_element_id(element_id))
    {
        return Err(BrowserBackendError::EvaluationResultInvalid);
    }
    Ok(result)
}

fn validate_find_query(query: &BackendFindQuery) -> Result<(), BrowserBackendError> {
    if query.text.trim().is_empty()
        || query.text.len() > MAX_FIND_TEXT_BYTES
        || query.maximum_matches == 0
        || query.maximum_matches > MAX_FIND_MATCHES
        || query
            .semantic_role
            .as_deref()
            .is_some_and(|role| !valid_token(role))
    {
        return Err(BrowserBackendError::InvalidInput);
    }
    Ok(())
}

pub(crate) async fn act(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    document_token: &str,
    action: BackendAction,
    before_dispatch: impl FnOnce() -> Result<(), BrowserServiceDisposition>,
) -> Result<BackendActionResult, BrowserBackendError> {
    validate_document_token(document_token)?;
    let webview = surface(app, surfaces, browser_instance_id)?;
    match action {
        BackendAction::SetZoom { zoom_percent } => {
            if !(25..=500).contains(&zoom_percent) {
                return Err(BrowserBackendError::InvalidInput);
            }
            dispatch_after_probe(require_current_document(&webview, document_token), before_dispatch, || {
                webview.set_zoom(f64::from(zoom_percent) / 100.0)
                    .map_err(|_| BrowserBackendError::ZoomUpdateFailed)
            }).await?
        }
        BackendAction::SetViewport {
            width_px,
            height_px,
            zoom_percent,
        } => {
            if width_px == 0
                || height_px == 0
                || width_px > 16_384
                || height_px > 16_384
                || !(25..=500).contains(&zoom_percent)
            {
                return Err(BrowserBackendError::InvalidInput);
            }
            let zoom_factor = f64::from(zoom_percent) / 100.0;
            dispatch_after_probe(require_current_document(&webview, document_token), before_dispatch, || {
                webview.set_size(LogicalSize::new(
                    f64::from(width_px) * zoom_factor,
                    f64::from(height_px) * zoom_factor,
                )).map_err(|_| BrowserBackendError::ViewportUpdateFailed)
            }).await?
        }
        action => {
            let script = action_script(document_token, action)?;
            before_dispatch().map_err(BrowserBackendError::DispatchBlocked)?;
            let result: BackendActionResult = evaluate(&webview, script).await?;
            validate_action_result(&result, document_token).map_err(|error| {
                if result.acted { BrowserBackendError::EffectUnconfirmed } else { error }
            })?;
            return Ok(result);
        }
    }
    let page: BackendPageMeta = evaluate(&webview, scripts::meta_script()).await
        .map_err(|_| BrowserBackendError::EffectUnconfirmed)?;
    validate_page_meta(&page).and_then(|()| require_document(&page, document_token))
        .map_err(|_| BrowserBackendError::EffectUnconfirmed)?;
    Ok(BackendActionResult {
        page,
        acted: true,
    })
}

async fn dispatch_after_probe<T>(
    probe: impl std::future::Future<Output = Result<(), BrowserBackendError>>,
    before_dispatch: impl FnOnce() -> Result<(), BrowserServiceDisposition>,
    dispatch: impl FnOnce() -> Result<T, BrowserBackendError>,
) -> Result<T, BrowserBackendError> {
    probe.await?;
    before_dispatch().map_err(BrowserBackendError::DispatchBlocked)?;
    dispatch()
}

pub(crate) async fn capture_viewport(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    document_token: &str,
    pending_root: &Path,
    before_dispatch: impl FnOnce() -> Result<(), BrowserServiceDisposition>,
) -> Result<BackendCapture, BrowserBackendError> {
    validate_document_token(document_token)?;
    let webview = surface(app, surfaces, browser_instance_id)?;
    let before: BackendPageMeta = evaluate(&webview, scripts::meta_script()).await?;
    validate_page_meta(&before)?;
    require_document(&before, document_token)?;
    let png_bytes = capture_png(&webview, pending_root, before_dispatch).await?;
    let (width_px, height_px) =
        png_dimensions(&png_bytes).ok_or(BrowserBackendError::CaptureFailed)?;
    let after: BackendPageMeta = evaluate(&webview, scripts::meta_script()).await?;
    validate_page_meta(&after)?;
    require_document(&after, document_token)?;
    Ok(BackendCapture {
        page: after,
        png_bytes,
        width_px,
        height_px,
    })
}

fn surface(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
) -> Result<Webview<tauri::Wry>, BrowserBackendError> {
    if browser_instance_id.is_empty() || browser_instance_id.len() > 128 {
        return Err(BrowserBackendError::InvalidInput);
    }
    let webview = surfaces
        .webview(app, browser_instance_id)
        .map_err(|_| BrowserBackendError::SurfaceUnavailable)?;
    let url = webview
        .url()
        .map_err(|_| BrowserBackendError::SurfaceUnavailable)?;
    require_readable_destination(url.as_str())?;
    Ok(webview)
}

fn require_readable_destination(url: &str) -> Result<(), BrowserBackendError> {
    // The hidden host starts blank before dispatching its approved navigation.
    // Do not read that document or mistake its startup state for a financial URL.
    if url == "about:blank" {
        return Err(BrowserBackendError::DocumentNotReady);
    }
    require_nonfinancial_url(url).map_err(|_| BrowserBackendError::FinancialPolicyDenied)
}

fn action_script(
    document_token: &str,
    action: BackendAction,
) -> Result<String, BrowserBackendError> {
    match action {
        BackendAction::Click { element_id } => {
            validate_element_id(&element_id)?;
            Ok(scripts::click_script(document_token, &element_id))
        }
        BackendAction::Type {
            element_id,
            text,
            replace_existing,
        } => {
            validate_element_id(&element_id)?;
            if text.len() > MAX_INPUT_TEXT_BYTES {
                return Err(BrowserBackendError::InvalidInput);
            }
            Ok(scripts::type_script(
                document_token,
                &element_id,
                &text,
                replace_existing,
            ))
        }
        BackendAction::Select { element_id, value } => {
            validate_element_id(&element_id)?;
            if value.is_empty() || value.len() > MAX_SELECT_VALUE_BYTES {
                return Err(BrowserBackendError::InvalidInput);
            }
            Ok(scripts::select_script(document_token, &element_id, &value))
        }
        BackendAction::Scroll {
            delta_x_px,
            delta_y_px,
        } => {
            if (delta_x_px == 0 && delta_y_px == 0)
                || delta_x_px.unsigned_abs() > 100_000
                || delta_y_px.unsigned_abs() > 100_000
            {
                return Err(BrowserBackendError::InvalidInput);
            }
            Ok(scripts::scroll_script(
                document_token,
                delta_x_px,
                delta_y_px,
            ))
        }
        BackendAction::Press { key } => Ok(scripts::press_script(
            document_token,
            key.as_javascript_key(),
        )),
        BackendAction::ClickPoint { point } => {
            Ok(scripts::click_point_script(document_token, point))
        }
        BackendAction::TypeAtPoint {
            point,
            text,
            replace_existing,
        } => {
            if text.len() > MAX_INPUT_TEXT_BYTES {
                return Err(BrowserBackendError::InvalidInput);
            }
            Ok(scripts::type_at_point_script(
                document_token,
                point,
                &text,
                replace_existing,
            ))
        }
        BackendAction::SetZoom { .. } | BackendAction::SetViewport { .. } => {
            Err(BrowserBackendError::InvalidInput)
        }
    }
}

async fn require_current_document(
    webview: &Webview<tauri::Wry>,
    document_token: &str,
) -> Result<(), BrowserBackendError> {
    let meta: BackendPageMeta = evaluate(webview, scripts::meta_script()).await?;
    validate_page_meta(&meta)?;
    require_document(&meta, document_token)
}

async fn evaluate<T: DeserializeOwned>(
    webview: &Webview<tauri::Wry>,
    script: String,
) -> Result<T, BrowserBackendError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    webview
        .eval_with_callback(script, move |raw| {
            if let Ok(mut sender) = sender.lock()
                && let Some(sender) = sender.take()
            {
                let _ = sender.send(raw);
            }
        })
        .map_err(|_| BrowserBackendError::EvaluationStartFailed)?;
    let raw = tokio::time::timeout(EVALUATION_TIMEOUT, receiver)
        .await
        .map_err(|_| BrowserBackendError::EvaluationTimeout)?
        .map_err(|_| BrowserBackendError::EvaluationResultUnavailable)?;
    decode_evaluation(&raw)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvaluationEnvelope<T> {
    ok: bool,
    data: Option<T>,
    error: Option<String>,
}

fn decode_evaluation<T: DeserializeOwned>(raw: &str) -> Result<T, BrowserBackendError> {
    let payload = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_owned());
    let envelope: EvaluationEnvelope<T> =
        serde_json::from_str(&payload).map_err(|_| BrowserBackendError::EvaluationResultInvalid)?;
    match (envelope.ok, envelope.data, envelope.error) {
        (true, Some(data), None) => Ok(data),
        (false, None, Some(error))
            if matches!(error.as_str(), "stale_document" | "visual_state_changed") =>
        {
            Err(BrowserBackendError::StaleDocument)
        }
        (false, None, Some(error)) if valid_script_error(&error) => {
            Err(BrowserBackendError::ScriptRejected(error))
        }
        _ => Err(BrowserBackendError::EvaluationResultInvalid),
    }
}

async fn capture_png(
    webview: &Webview<tauri::Wry>,
    pending_root: &Path,
    before_dispatch: impl FnOnce() -> Result<(), BrowserServiceDisposition>,
) -> Result<Vec<u8>, BrowserBackendError> {
    #[cfg(not(windows))]
    {
        let _ = (webview, pending_root, before_dispatch);
        return Err(BrowserBackendError::UnsupportedPlatform);
    }

    #[cfg(windows)]
    {
        let metadata = std::fs::symlink_metadata(pending_root)
            .map_err(|_| BrowserBackendError::CaptureStorageUnavailable)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(BrowserBackendError::CaptureStorageUnavailable);
        }
        let nonce =
            ipc::random_hex(16).map_err(|_| BrowserBackendError::CaptureStorageUnavailable)?;
        let pending = PendingCapture(pending_root.join(format!("capture-{nonce}.png")));
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = Arc::new(Mutex::new(Some(sender)));
        let start_sender = Arc::clone(&sender);
        let path = pending.0.clone();
        let late_cleanup_path = pending.0.clone();
        before_dispatch().map_err(BrowserBackendError::DispatchBlocked)?;
        webview
            .with_webview(move |platform_webview| {
                let completion_sender = Arc::clone(&sender);
                let started = yichen_webview_native::capture_preview_png(
                    &platform_webview.controller(),
                    path,
                    move |succeeded| {
                        let mut delivered = false;
                        if let Ok(mut sender) = completion_sender.lock()
                            && let Some(sender) = sender.take()
                        {
                            delivered = sender.send(succeeded).is_ok();
                        }
                        if !delivered {
                            let _ = std::fs::remove_file(&late_cleanup_path);
                        }
                    },
                );
                if started.is_err()
                    && let Ok(mut sender) = start_sender.lock()
                    && let Some(sender) = sender.take()
                {
                    let _ = sender.send(false);
                }
            })
            .map_err(|_| BrowserBackendError::CaptureStartFailed)?;
        let succeeded = tokio::time::timeout(CAPTURE_TIMEOUT, receiver)
            .await
            .map_err(|_| BrowserBackendError::CaptureTimeout)?
            .map_err(|_| BrowserBackendError::CaptureFailed)?;
        if !succeeded {
            return Err(BrowserBackendError::CaptureFailed);
        }
        let metadata = std::fs::metadata(&pending.0)
            .map_err(|_| BrowserBackendError::CaptureStorageUnavailable)?;
        if metadata.len() == 0 || metadata.len() > MAX_CAPTURE_BYTES {
            return Err(BrowserBackendError::CaptureTooLarge);
        }
        let bytes = std::fs::read(&pending.0)
            .map_err(|_| BrowserBackendError::CaptureStorageUnavailable)?;
        if !valid_png(&bytes) {
            return Err(BrowserBackendError::CaptureFailed);
        }
        Ok(bytes)
    }
}

struct PendingCapture(PathBuf);

impl Drop for PendingCapture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn validate_action_result(
    result: &BackendActionResult,
    document_token: &str,
) -> Result<(), BrowserBackendError> {
    validate_page_meta(&result.page)?;
    require_document(&result.page, document_token)?;
    if !result.acted {
        return Err(BrowserBackendError::EvaluationResultInvalid);
    }
    Ok(())
}

fn validate_page_meta(meta: &BackendPageMeta) -> Result<(), BrowserBackendError> {
    require_readable_destination(&meta.url)?;
    validate_document_token(&meta.document_token)?;
    if meta.url.len() > 8_192
        || meta.title.len() > 1_024
        || !matches!(
            meta.ready_state.as_str(),
            "loading" | "interactive" | "complete"
        )
        || meta.ready != matches!(meta.ready_state.as_str(), "interactive" | "complete")
        || meta.viewport_width_px == 0
        || meta.viewport_height_px == 0
        || meta.viewport_width_px > 16_384
        || meta.viewport_height_px > 16_384
        || meta.device_scale_milli == 0
        || meta.device_scale_milli > 8_000
        || meta.scroll_x_px.unsigned_abs() > 10_000_000
        || meta.scroll_y_px.unsigned_abs() > 10_000_000
    {
        return Err(BrowserBackendError::EvaluationResultInvalid);
    }
    Ok(())
}

fn require_document(
    meta: &BackendPageMeta,
    document_token: &str,
) -> Result<(), BrowserBackendError> {
    if meta.document_token == document_token {
        Ok(())
    } else {
        Err(BrowserBackendError::StaleDocument)
    }
}

fn validate_document_token(value: &str) -> Result<(), BrowserBackendError> {
    if value.len() >= 12
        && value.len() <= 96
        && value.starts_with("doc-")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        Ok(())
    } else {
        Err(BrowserBackendError::InvalidInput)
    }
}

fn validate_element_id(value: &str) -> Result<(), BrowserBackendError> {
    if valid_element_id(value) {
        Ok(())
    } else {
        Err(BrowserBackendError::InvalidInput)
    }
}

fn valid_element_id(value: &str) -> bool {
    value.len() >= 8
        && value.len() <= 96
        && value.starts_with("el-")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn valid_semantic_node(node: &BackendSemanticNode) -> bool {
    valid_token(&node.role)
        && node.label.len() <= 1_024
        && node.value.as_ref().is_none_or(|value| value.len() <= 1_024)
        && node.states.len() <= 32
        && node.states.iter().all(|state| valid_token(state))
        && node.element_id.as_deref().is_none_or(valid_element_id)
}

fn valid_script_error(value: &str) -> bool {
    matches!(
        value,
        "financial_destination_denied"
            | "stale_document"
            | "stale_element"
            | "element_not_visible"
            | "element_not_clickable"
            | "element_not_editable"
            | "select_value_missing"
            | "source_unavailable"
            | "point_outside_viewport"
            | "point_target_missing"
            | "visual_state_changed"
            | "script_failed"
    )
}

fn valid_png(bytes: &[u8]) -> bool {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 45
        || bytes.get(..8) != Some(SIGNATURE.as_slice())
        || bytes.get(8..12) != Some(13_u32.to_be_bytes().as_slice())
        || bytes.get(12..16) != Some(b"IHDR".as_slice())
        || bytes.get(bytes.len() - 12..bytes.len() - 8) != Some(0_u32.to_be_bytes().as_slice())
        || bytes.get(bytes.len() - 8..bytes.len() - 4) != Some(b"IEND".as_slice())
    {
        return false;
    }
    png_dimensions(bytes).is_some()
}

pub(crate) fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || bytes.get(..16)? != b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    (width > 0 && height > 0 && width <= MAX_CAPTURE_EDGE_PX && height <= MAX_CAPTURE_EDGE_PX)
        .then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_dispatch_rechecks_authority_after_the_pending_probe() {
        use std::cell::Cell;
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        for stop in [Some(BrowserServiceDisposition::Cancelled), Some(BrowserServiceDisposition::TimedOut),
            Some(BrowserServiceDisposition::SitePolicyDenied), None] {
            let (ready, probe) = tokio::sync::oneshot::channel();
            let revoked = Cell::new(None);
            let dispatches = Cell::new(0);
            let mut invocation = std::pin::pin!(dispatch_after_probe(
                async { probe.await.map_err(|_| BrowserBackendError::EvaluationResultUnavailable) },
                || revoked.get().map_or(Ok(()), Err),
                || {
                    dispatches.set(dispatches.get() + 1);
                    Ok(())
                },
            ));
            let mut context = Context::from_waker(Waker::noop());
            assert!(invocation.as_mut().poll(&mut context).is_pending());
            revoked.set(stop);
            ready.send(()).unwrap();
            assert_eq!(invocation.as_mut().poll(&mut context), Poll::Ready(
                stop.map_or(Ok(()), |reason| Err(BrowserBackendError::DispatchBlocked(reason))),
            ));
            assert_eq!(dispatches.get(), usize::from(stop.is_none()));
        }
    }

    #[test]
    fn blank_startup_document_is_pending_without_loosening_url_policy() {
        assert_eq!(
            require_readable_destination("about:blank"),
            Err(BrowserBackendError::DocumentNotReady)
        );
        assert_eq!(require_readable_destination("https://example.com/"), Ok(()));
        for destination in [
            "about:blank#wallet",
            "https://open.alipay.com/",
            "https://example.com/checkout",
            "https://example.com/#/wallet",
            "https://8.8.8.8/",
            "file:///C:/private.txt",
            "data:text/html,private",
            "javascript:alert(1)",
        ] {
            assert_eq!(
                require_readable_destination(destination),
                Err(BrowserBackendError::FinancialPolicyDenied),
                "{destination}"
            );
        }
    }

    #[test]
    fn financial_script_and_meta_cannot_escape_as_success() {
        assert_eq!(
            decode_evaluation::<BackendPageMeta>(
                r#"{"ok":false,"error":"financial_destination_denied"}"#
            ),
            Err(BrowserBackendError::ScriptRejected(
                "financial_destination_denied".to_owned()
            ))
        );
        let meta: BackendPageMeta = serde_json::from_str(r#"{"document_token":"doc-12345678","url":"https://example.com/checkout","title":"Forbidden","ready_state":"complete","ready":true,"viewport_width_px":800,"viewport_height_px":600,"device_scale_milli":1000,"scroll_x_px":0,"scroll_y_px":0}"#).unwrap();
        assert_eq!(
            validate_page_meta(&meta),
            Err(BrowserBackendError::FinancialPolicyDenied)
        );
    }

    #[test]
    fn callback_decoder_accepts_tauri_string_and_direct_json() {
        let payload = r#"{"ok":true,"data":{"document_token":"doc-12345678","url":"https://example.com","title":"Example","ready_state":"complete","ready":true,"viewport_width_px":800,"viewport_height_px":600,"device_scale_milli":1000,"scroll_x_px":0,"scroll_y_px":0}}"#;
        let direct: BackendPageMeta = decode_evaluation(payload).expect("direct JSON callback");
        let encoded = serde_json::to_string(payload).expect("Tauri callback JSON string");
        let wrapped: BackendPageMeta = decode_evaluation(&encoded).expect("wrapped callback");
        assert_eq!(direct, wrapped);
    }

    #[test]
    fn callback_decoder_rejects_unknown_or_unclosed_results() {
        let unknown = r#"{"ok":false,"error":"page_owned_by_someone_else"}"#;
        assert_eq!(
            decode_evaluation::<BackendPageMeta>(unknown),
            Err(BrowserBackendError::EvaluationResultInvalid)
        );
        let unclosed = r#"{"ok":true}"#;
        assert_eq!(
            decode_evaluation::<BackendPageMeta>(unclosed),
            Err(BrowserBackendError::EvaluationResultInvalid)
        );
    }

    #[test]
    fn action_builder_accepts_only_typed_bounded_inputs() {
        assert!(
            action_script(
                "doc-12345678",
                BackendAction::Click {
                    element_id: "el-1-12345678".to_owned()
                }
            )
            .is_ok()
        );
        assert_eq!(
            action_script(
                "doc-12345678",
                BackendAction::Scroll {
                    delta_x_px: 0,
                    delta_y_px: 0,
                }
            ),
            Err(BrowserBackendError::InvalidInput)
        );
        assert_eq!(
            action_script(
                "doc-12345678",
                BackendAction::Type {
                    element_id: "not an element".to_owned(),
                    text: "safe".to_owned(),
                    replace_existing: true,
                }
            ),
            Err(BrowserBackendError::InvalidInput)
        );
    }

    #[test]
    fn find_rejects_whitespace_only_text() {
        let query = BackendFindQuery {
            text: " \t\r\n ".to_owned(),
            semantic_role: None,
            exact: false,
            maximum_matches: 1,
        };
        assert_eq!(
            validate_find_query(&query),
            Err(BrowserBackendError::InvalidInput)
        );
    }

    #[test]
    fn png_validation_requires_signature_ihdr_dimensions_and_iend() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&800_u32.to_be_bytes());
        png.extend_from_slice(&600_u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.extend_from_slice(&[0; 4]);
        png.extend_from_slice(&0_u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0; 4]);
        assert!(valid_png(&png));

        let mut wrong_signature = png.clone();
        wrong_signature[1] = b'J';
        assert!(!valid_png(&wrong_signature));
        let mut zero_width = png;
        zero_width[16..20].copy_from_slice(&0_u32.to_be_bytes());
        assert!(!valid_png(&zero_width));
    }

    #[test]
    fn png_dimensions_reject_zero_and_unbounded_ihdr_edges() {
        let mut header = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        header.extend_from_slice(&800_u32.to_be_bytes());
        header.extend_from_slice(&600_u32.to_be_bytes());
        assert_eq!(png_dimensions(&header), Some((800, 600)));
        header[16..20].copy_from_slice(&0_u32.to_be_bytes());
        assert_eq!(png_dimensions(&header), None);
        header[16..20].copy_from_slice(&(MAX_CAPTURE_EDGE_PX + 1).to_be_bytes());
        assert_eq!(png_dimensions(&header), None);
    }
}
