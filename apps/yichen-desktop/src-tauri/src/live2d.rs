use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, Runtime, Webview,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};
use yichen_webview_native::{ClipRect, ClipRegion};
#[cfg(windows)]
use yichen_webview_native::{
    apply_window_clip_region, enumerate_visible_top_level_windows, primary_mouse_button_pressed,
};

use crate::ipc_caller::is_main_renderer;

const WINDOW_LABEL: &str = "live2d";
const REPLY_WINDOW_LABEL: &str = "live2d-reply";
const STATUS_WINDOW_LABEL: &str = "live2d-status";
const SETTINGS_EVENT: &str = "yichen://live2d-settings";
const CONTROL_EVENT: &str = "yichen://live2d-control";
const CLOSED_EVENT: &str = "yichen://live2d-closed";
const READY_EVENT: &str = "yichen://live2d-ready";
const SURFACE_EDIT_EVENT: &str = "yichen://live2d-surface-edit";
const WINDOW_WIDTH: f64 = 440.0;
const WINDOW_HEIGHT: f64 = 640.0;
const EDGE_MARGIN: i32 = 12;
const MIN_SCALE: f64 = 0.5;
const MAX_SCALE: f64 = 4.0;
const MAX_DESKTOP_COORDINATE: i32 = 1_000_000;
const NATIVE_DRAG_POLL_MS: u64 = 16;
const NATIVE_DRAG_INITIAL_GRACE_MS: u64 = 100;
const NATIVE_DRAG_MAX_MS: u64 = 60_000;
const WINDOW_CLOSE_POLL_MS: u64 = 10;
const WINDOW_CLOSE_TIMEOUT_MS: u64 = 2_000;

#[derive(Default)]
pub struct DesktopLive2dState {
    desired_enabled: AtomicBool,
    bubbles_editing: AtomicBool,
    bubble_duration_ms: AtomicU64,
    input_region_generation: AtomicU64,
    next_control_sequence: AtomicU64,
    next_lifecycle_owner: AtomicU64,
    active_lifecycle_owner: AtomicU64,
    latest_lifecycle_generation: AtomicU64,
    window_owner: AtomicU64,
    window_owner_generation: AtomicU64,
    lifecycle: tokio::sync::Mutex<()>,
    settings: Mutex<Option<Live2dWindowSettings>>,
    replay: Mutex<Live2dControlReplay>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Live2dWindowSettings {
    enabled: bool,
    #[serde(default = "default_live2d_model_id")]
    model_id: String,
    #[serde(default)]
    runtime_model_path: Option<String>,
    #[serde(default)]
    runtime_session_owner: Option<String>,
    #[serde(default)]
    runtime_generation: u64,
    always_on_top: bool,
    quality: String,
    scale: f64,
    reply_bubble_geometry: Option<Live2dBubbleGeometrySettings>,
    status_bubble_geometry: Option<Live2dBubbleGeometrySettings>,
    bubble_font_size: f64,
    bubble_font_style: String,
    bubble_opacity: f64,
    bubble_border_color: String,
    bubble_background_color: String,
    bubble_duration_ms: u64,
    idle_motion: bool,
    pointer_tracking: bool,
    reply_motion: bool,
    text_lip_sync: bool,
    lip_sync_strength: f64,
    expression: String,
    activity_bindings: Live2dActivityBindingsSettings,
}

fn default_live2d_model_id() -> String {
    "hiyori".to_owned()
}

impl DesktopLive2dState {
    fn begin_lifecycle_owner(&self) -> u64 {
        let owner = self
            .next_lifecycle_owner
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.active_lifecycle_owner.store(owner, Ordering::SeqCst);
        self.latest_lifecycle_generation.store(0, Ordering::SeqCst);
        self.desired_enabled.store(false, Ordering::SeqCst);
        owner
    }

    fn claim_lifecycle(&self, owner: u64, generation: u64) -> Result<(), &'static str> {
        if owner == 0
            || generation == 0
            || self.active_lifecycle_owner.load(Ordering::SeqCst) != owner
        {
            return Err("live2d.lifecycle_superseded");
        }
        let previous = self
            .latest_lifecycle_generation
            .fetch_max(generation, Ordering::SeqCst);
        if generation <= previous {
            return Err("live2d.lifecycle_superseded");
        }
        Ok(())
    }

    fn ensure_lifecycle_current(&self, owner: u64, generation: u64) -> Result<(), &'static str> {
        if self.active_lifecycle_owner.load(Ordering::SeqCst) != owner
            || self.latest_lifecycle_generation.load(Ordering::SeqCst) != generation
        {
            return Err("live2d.lifecycle_superseded");
        }
        Ok(())
    }

    fn remember_window_owner(&self, owner: u64, generation: u64) {
        self.window_owner.store(owner, Ordering::SeqCst);
        self.window_owner_generation
            .store(generation, Ordering::SeqCst);
    }

    fn clear_window_owner(&self) {
        self.window_owner.store(0, Ordering::SeqCst);
        self.window_owner_generation.store(0, Ordering::SeqCst);
    }

    fn invalidate_surface_runtime(&self) {
        self.desired_enabled.store(false, Ordering::SeqCst);
        self.input_region_generation.fetch_add(1, Ordering::SeqCst);
        self.clear_window_owner();
    }

    fn remember_settings(&self, settings: &Live2dWindowSettings) -> Result<(), &'static str> {
        *self
            .settings
            .lock()
            .map_err(|_| "live2d.state_unavailable")? = Some(settings.clone());
        Ok(())
    }

    fn settings_snapshot(&self) -> Result<Live2dWindowSettings, &'static str> {
        self.settings
            .lock()
            .map_err(|_| "live2d.state_unavailable")?
            .clone()
            .ok_or("live2d.settings_unavailable")
    }

    pub(crate) fn closed_detail(&self) -> Option<Live2dClosedDetail> {
        let settings = self.settings_snapshot().ok()?;
        if !valid_runtime_handshake(
            settings.runtime_session_owner.as_deref(),
            settings.runtime_generation,
        ) {
            return None;
        }
        Some(Live2dClosedDetail {
            session_owner: settings.runtime_session_owner?,
            runtime_generation: settings.runtime_generation,
        })
    }

    fn ensure_surface_runtime_current(
        &self,
        session_owner: &str,
        runtime_generation: u64,
    ) -> Result<(), &'static str> {
        if !valid_runtime_handshake(Some(session_owner), runtime_generation) {
            return Err("live2d.runtime_handshake_invalid");
        }
        let window_owner = self.window_owner.load(Ordering::SeqCst);
        if !self.desired_enabled.load(Ordering::SeqCst)
            || window_owner == 0
            || self.active_lifecycle_owner.load(Ordering::SeqCst) != window_owner
            || self.window_owner_generation.load(Ordering::SeqCst)
                != self.latest_lifecycle_generation.load(Ordering::SeqCst)
        {
            return Err("live2d.surface_runtime_superseded");
        }
        let settings = self.settings_snapshot()?;
        if !settings.enabled
            || settings.runtime_session_owner.as_deref() != Some(session_owner)
            || settings.runtime_generation != runtime_generation
        {
            return Err("live2d.surface_runtime_superseded");
        }
        Ok(())
    }
}

#[tauri::command]
pub fn live2d_lifecycle_begin(
    state: tauri::State<'_, DesktopLive2dState>,
    caller: Webview,
) -> Result<u64, &'static str> {
    require_lifecycle_owner(&caller)?;
    let owner = state.begin_lifecycle_owner();
    if owner == 0 {
        return Err("live2d.lifecycle_unavailable");
    }
    Ok(owner)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Live2dBubbleGeometrySettings {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Live2dClosedDetail {
    session_owner: String,
    runtime_generation: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Live2dBubbleLayoutSettings {
    reply: Live2dBubbleGeometrySettings,
    status: Live2dBubbleGeometrySettings,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Live2dVisibleWindowRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[tauri::command]
pub async fn live2d_visible_window_rects(
    window: WebviewWindow,
) -> Result<Vec<Live2dVisibleWindowRect>, &'static str> {
    if window.label() != WINDOW_LABEL {
        return Err("live2d.model_window_required");
    }
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            enumerate_visible_top_level_windows()
                .into_iter()
                .map(|rect| Live2dVisibleWindowRect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                })
                .collect()
        })
        .await
        .map_err(|_| "live2d.window_enumeration_failed")
    }
    #[cfg(not(windows))]
    Ok(Vec::new())
}

#[derive(Clone, Debug, Deserialize)]
pub struct Live2dWindowInputRegion {
    surface_width: u32,
    surface_height: u32,
    visible_rects: Vec<Live2dWindowInputRect>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Live2dWindowInputRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Live2dBubbleGeometrySettings {
    fn validate(&self) -> bool {
        (-100_000..=100_000).contains(&self.x)
            && (-100_000..=100_000).contains(&self.y)
            && (180..=2_400).contains(&self.width)
            && (64..=1_600).contains(&self.height)
    }
}

impl Live2dWindowInputRegion {
    fn to_clip_region(&self) -> Result<ClipRegion, &'static str> {
        if self.visible_rects.is_empty() {
            return Err("live2d.input_region_invalid");
        }
        ClipRegion::new(
            self.surface_width,
            self.surface_height,
            self.visible_rects
                .iter()
                .map(|rect| ClipRect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                })
                .collect(),
        )
        .map_err(|_| "live2d.input_region_invalid")
    }

    fn full_clip_region(&self) -> Result<ClipRegion, &'static str> {
        ClipRegion::new(
            self.surface_width,
            self.surface_height,
            vec![ClipRect {
                x: 0,
                y: 0,
                width: self.surface_width,
                height: self.surface_height,
            }],
        )
        .map_err(|_| "live2d.input_region_invalid")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Live2dActivityBindingSettings {
    motion_group: String,
    motion_index: usize,
    expression: String,
}

fn live2d_motion_group_size(group: &str) -> Option<usize> {
    match group {
        "Idle" => Some(9),
        "TapBody" => Some(1),
        _ => None,
    }
}

impl Live2dActivityBindingSettings {
    fn validate(&self) -> bool {
        let motion_valid = self.motion_group == "none" && self.motion_index == 0
            || live2d_motion_group_size(&self.motion_group)
                .is_some_and(|size| self.motion_index < size);
        motion_valid
            && matches!(
                self.expression.as_str(),
                "none" | "auto" | "neutral" | "happy" | "focused"
            )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Live2dActivityBindingsSettings {
    processing: Live2dActivityBindingSettings,
    thinking: Live2dActivityBindingSettings,
    tool: Live2dActivityBindingSettings,
    reply: Live2dActivityBindingSettings,
}

impl Live2dActivityBindingsSettings {
    fn validate(&self) -> bool {
        self.processing.validate()
            && self.thinking.validate()
            && self.tool.validate()
            && self.reply.validate()
    }
}

impl Live2dWindowSettings {
    fn validate(&self) -> Result<(), &'static str> {
        if !valid_live2d_model_selection(&self.model_id, self.runtime_model_path.as_deref())
            || !valid_runtime_handshake(
                self.runtime_session_owner.as_deref(),
                self.runtime_generation,
            )
            || !matches!(self.quality.as_str(), "low" | "balanced" | "high")
            || !matches!(
                self.expression.as_str(),
                "auto" | "neutral" | "happy" | "focused"
            )
            || !self.scale.is_finite()
            || !(MIN_SCALE..=MAX_SCALE).contains(&self.scale)
            || (self.scale * 2.0 - (self.scale * 2.0).round()).abs() > f64::EPSILON
            || self
                .reply_bubble_geometry
                .as_ref()
                .is_some_and(|value| !value.validate())
            || self
                .status_bubble_geometry
                .as_ref()
                .is_some_and(|value| !value.validate())
            || !self.bubble_font_size.is_finite()
            || !(10.0..=32.0).contains(&self.bubble_font_size)
            || !matches!(
                self.bubble_font_style.as_str(),
                "system" | "rounded" | "serif" | "monospace"
            )
            || !self.bubble_opacity.is_finite()
            || !(0.2..=1.0).contains(&self.bubble_opacity)
            || !valid_hex_color(&self.bubble_border_color)
            || !valid_hex_color(&self.bubble_background_color)
            || !(120_000..=3_600_000).contains(&self.bubble_duration_ms)
            || !self.lip_sync_strength.is_finite()
            || !(0.0..=1.0).contains(&self.lip_sync_strength)
            || !self.activity_bindings.validate()
        {
            return Err("live2d.settings_invalid");
        }
        Ok(())
    }
}

fn valid_runtime_handshake(owner: Option<&str>, generation: u64) -> bool {
    match (owner, generation) {
        (None, 0) => true,
        (Some(owner), generation) if generation > 0 => {
            !owner.is_empty()
                && owner.len() <= 96
                && owner
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-' | b'_'))
        }
        _ => false,
    }
}

fn valid_live2d_model_selection(model_id: &str, runtime_model_path: Option<&str>) -> bool {
    if model_id == "hiyori" {
        return runtime_model_path.is_none();
    }
    let Some(package_id) = model_id.strip_prefix("managed.") else {
        return false;
    };
    if package_id.is_empty()
        || package_id.len() > 64
        || !package_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || !package_id
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
    {
        return false;
    }
    let Some(path) = runtime_model_path else {
        return false;
    };
    if path.len() > 4_096 || path.contains(['?', '#', '\0']) {
        return false;
    }
    let encoded_id =
        percent_encoding::utf8_percent_encode(package_id, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    path.starts_with(&format!(
        "http://yichen-avatar.localhost/live2d/{encoded_id}/"
    )) || path.starts_with(&format!("yichen-avatar://localhost/live2d/{encoded_id}/"))
}

fn valid_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Live2dWindowControl {
    Reply {
        text: String,
        animate: bool,
    },
    Status {
        phase: Option<String>,
        text: Option<String>,
    },
    Motion {
        group: String,
        index: Option<usize>,
    },
    Cue {
        cue: String,
    },
    FixedMouth {
        open: bool,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Live2dWindowControlMessage {
    sequence: u64,
    control: Live2dWindowControl,
}

impl Live2dWindowControl {
    fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Reply { text, .. } if text.chars().count() <= 16_384 => Ok(()),
            Self::Status { phase, text, .. }
                if match (phase.as_deref(), text.as_deref()) {
                    (None, None) => true,
                    (Some("processing" | "thinking" | "tool"), Some(value)) => {
                        !value.trim().is_empty() && value.chars().count() <= 256
                    }
                    _ => false,
                } =>
            {
                Ok(())
            }
            Self::Motion { group, index }
                if live2d_motion_group_size(group)
                    .is_some_and(|size| index.is_none_or(|value| value < size)) =>
            {
                Ok(())
            }
            Self::Cue { cue }
                if matches!(cue.as_str(), "processing" | "thinking" | "tool" | "reply") =>
            {
                Ok(())
            }
            Self::FixedMouth { open: _ } => Ok(()),
            _ => Err("live2d.control_invalid"),
        }
    }
}

#[derive(Default)]
struct Live2dControlReplay {
    reply: Option<CachedLive2dReply>,
    status: Option<Live2dWindowControlMessage>,
}

struct CachedLive2dReply {
    message: Live2dWindowControlMessage,
    received_at: Instant,
}

impl Live2dControlReplay {
    fn remember(&mut self, message: &Live2dWindowControlMessage) {
        match &message.control {
            Live2dWindowControl::Reply { text, animate } => {
                let replay_animation = *animate
                    || self.reply.as_ref().is_some_and(|previous| {
                        matches!(
                            &previous.message.control,
                            Live2dWindowControl::Reply {
                                text: previous_text,
                                animate: true,
                            } if text.starts_with(previous_text)
                        )
                    });
                self.reply = Some(CachedLive2dReply {
                    message: Live2dWindowControlMessage {
                        sequence: message.sequence,
                        control: Live2dWindowControl::Reply {
                            text: text.clone(),
                            animate: replay_animation,
                        },
                    },
                    received_at: Instant::now(),
                });
            }
            Live2dWindowControl::Status { phase, text } => {
                self.status = if phase.is_some() && text.is_some() {
                    Some(message.clone())
                } else {
                    None
                };
            }
            _ => {}
        }
    }

    fn snapshots(&mut self, bubble_duration_ms: u64) -> Vec<Live2dWindowControlMessage> {
        if self.reply.as_ref().is_some_and(|reply| {
            reply.received_at.elapsed() >= Duration::from_millis(bubble_duration_ms)
        }) {
            self.reply = None;
        }
        self.status
            .iter()
            .cloned()
            .chain(self.reply.iter().map(|reply| reply.message.clone()))
            .collect()
    }

    fn clear(&mut self) {
        self.reply = None;
        self.status = None;
    }
}

#[tauri::command]
pub async fn live2d_window_apply(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    caller: Webview,
    lifecycle_owner: u64,
    lifecycle_generation: u64,
    settings: Live2dWindowSettings,
) -> Result<(), &'static str> {
    require_lifecycle_owner(&caller)?;
    settings.validate()?;
    if settings.enabled && settings.runtime_model_path.is_none() {
        return Err("live2d.model_selection_required");
    }
    state.claim_lifecycle(lifecycle_owner, lifecycle_generation)?;
    // Generation is claimed before waiting, so a later close supersedes an
    // older apply without blocking an async-runtime worker thread.
    let _lifecycle = state.lifecycle.lock().await;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    state.remember_settings(&settings)?;
    state
        .desired_enabled
        .store(settings.enabled, Ordering::SeqCst);
    state
        .bubble_duration_ms
        .store(settings.bubble_duration_ms, Ordering::SeqCst);
    if !settings.enabled {
        state.bubbles_editing.store(false, Ordering::SeqCst);
        state.invalidate_surface_runtime();
        let close_result = close_window(&app).await;
        let replay_result = state
            .replay
            .lock()
            .map(|mut replay| replay.clear())
            .map_err(|_| "live2d.state_unavailable");
        close_result?;
        return replay_result;
    }

    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    let model_window = if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        resize_for_scale(&app, &window, settings.scale)?;
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        window
            .set_always_on_top(settings.always_on_top)
            .map_err(|_| "live2d.window_update_failed")?;
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        window.show().map_err(|_| "live2d.window_update_failed")?;
        window
    } else {
        // Tauri documents WebviewWindowBuilder creation from synchronous commands as
        // deadlock-prone on Windows, so this command intentionally remains async.
        let size = desired_window_size(&app, settings.scale)?;
        crate::webview2::prepare_creation()?;
        let window = WebviewWindowBuilder::new(
            &app,
            WINDOW_LABEL,
            WebviewUrl::App("index.html?yichen-live2d=1".into()),
        )
        .title("易辰 AI 形象")
        .inner_size(size.width, size.height)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .decorations(false)
        .shadow(false)
        .transparent(true)
        .always_on_top(settings.always_on_top)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        .build()
        .map_err(|_| "live2d.window_create_failed")?;

        if let Err(error) = crate::webview2::check_created_webview(window.as_ref()) {
            let _ = window.close();
            return Err(error);
        }
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        move_to_primary_bottom_right(&app, &window)?;
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        window.show().map_err(|_| "live2d.window_create_failed")?;
        window
    };

    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;

    let reply_window = ensure_bubble_window(
        &app,
        REPLY_WINDOW_LABEL,
        "reply",
        420.0,
        220.0,
        settings.always_on_top,
    )?;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    let status_window = ensure_bubble_window(
        &app,
        STATUS_WINDOW_LABEL,
        "status",
        300.0,
        76.0,
        settings.always_on_top,
    )?;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    apply_bubble_geometry(
        &app,
        &reply_window,
        settings.reply_bubble_geometry.as_ref(),
        BubbleKind::Reply,
    )?;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    apply_bubble_geometry(
        &app,
        &status_window,
        settings.status_bubble_geometry.as_ref(),
        BubbleKind::Status,
    )?;
    for window in [&model_window, &reply_window, &status_window] {
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        window
            .set_always_on_top(settings.always_on_top)
            .map_err(|_| "live2d.window_update_failed")?;
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        let _ = window.emit(SETTINGS_EVENT, &settings);
    }
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    state.remember_window_owner(lifecycle_owner, lifecycle_generation);
    Ok(())
}

#[tauri::command]
pub async fn live2d_bubbles_apply(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    caller: Webview,
    lifecycle_owner: u64,
    lifecycle_generation: u64,
    settings: Live2dWindowSettings,
) -> Result<(), &'static str> {
    require_lifecycle_owner(&caller)?;
    settings.validate()?;
    state.claim_lifecycle(lifecycle_owner, lifecycle_generation)?;
    let _lifecycle = state.lifecycle.lock().await;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    state.remember_settings(&settings)?;
    state.desired_enabled.store(true, Ordering::SeqCst);
    state
        .bubble_duration_ms
        .store(settings.bubble_duration_ms, Ordering::SeqCst);
    let reply_window = ensure_bubble_window(
        &app,
        REPLY_WINDOW_LABEL,
        "reply",
        420.0,
        220.0,
        settings.always_on_top,
    )?;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    let status_window = ensure_bubble_window(
        &app,
        STATUS_WINDOW_LABEL,
        "status",
        300.0,
        76.0,
        settings.always_on_top,
    )?;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    apply_bubble_geometry(
        &app,
        &reply_window,
        settings.reply_bubble_geometry.as_ref(),
        BubbleKind::Reply,
    )?;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    apply_bubble_geometry(
        &app,
        &status_window,
        settings.status_bubble_geometry.as_ref(),
        BubbleKind::Status,
    )?;
    for window in [&reply_window, &status_window] {
        state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
        window
            .set_always_on_top(settings.always_on_top)
            .map_err(|_| "live2d.window_update_failed")?;
        let _ = window.emit(SETTINGS_EVENT, &settings);
    }
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    state.remember_window_owner(lifecycle_owner, lifecycle_generation);
    Ok(())
}

#[tauri::command]
pub async fn live2d_bubbles_close(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    caller: Webview,
    lifecycle_owner: u64,
    lifecycle_generation: u64,
) -> Result<(), &'static str> {
    require_lifecycle_owner(&caller)?;
    state.claim_lifecycle(lifecycle_owner, lifecycle_generation)?;
    let _lifecycle = state.lifecycle.lock().await;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    state.bubbles_editing.store(false, Ordering::SeqCst);
    state.invalidate_surface_runtime();
    let close_result = close_bubble_windows(&app).await;
    let replay_result = state
        .replay
        .lock()
        .map(|mut replay| replay.clear())
        .map_err(|_| "live2d.state_unavailable");
    close_result?;
    replay_result
}

#[tauri::command]
pub async fn live2d_window_close(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    caller: Webview,
    lifecycle_owner: u64,
    lifecycle_generation: u64,
    notify_main: bool,
) -> Result<(), &'static str> {
    require_lifecycle_owner(&caller)?;
    state.claim_lifecycle(lifecycle_owner, lifecycle_generation)?;
    let _lifecycle = state.lifecycle.lock().await;
    state.ensure_lifecycle_current(lifecycle_owner, lifecycle_generation)?;
    let closed_detail = state.closed_detail();
    state.bubbles_editing.store(false, Ordering::SeqCst);
    state.invalidate_surface_runtime();
    let close_result = close_window(&app).await;
    let replay_result = state
        .replay
        .lock()
        .map(|mut replay| replay.clear())
        .map_err(|_| "live2d.state_unavailable");
    close_result?;
    replay_result?;
    if notify_main {
        app.emit_to("main", CLOSED_EVENT, closed_detail)
            .map_err(|_| "live2d.close_delivery_failed")?;
    }
    Ok(())
}

#[tauri::command]
pub async fn live2d_window_start_drag(
    state: tauri::State<'_, DesktopLive2dState>,
    window: WebviewWindow,
    session_owner: String,
    runtime_generation: u64,
) -> Result<(), &'static str> {
    if !is_live2d_window(window.label()) {
        return Err("live2d.window_required");
    }
    {
        // Serialize the identity check and drag enqueue with apply/close. The
        // lock is released before waiting for mouse-up so force-close is never
        // held behind a user's drag gesture.
        let _lifecycle = state.lifecycle.lock().await;
        state.ensure_surface_runtime_current(&session_owner, runtime_generation)?;
        window
            .start_dragging()
            .map_err(|_| "live2d.window_drag_failed")?;
    }

    #[cfg(windows)]
    {
        let started = Instant::now();
        let mut observed_press = false;
        loop {
            state.ensure_surface_runtime_current(&session_owner, runtime_generation)?;
            let pressed = primary_mouse_button_pressed();
            observed_press |= pressed;
            let elapsed = started.elapsed();
            if !pressed
                && (observed_press
                    || elapsed >= Duration::from_millis(NATIVE_DRAG_INITIAL_GRACE_MS))
            {
                return Ok(());
            }
            if elapsed >= Duration::from_millis(NATIVE_DRAG_MAX_MS) {
                return Err("live2d.window_drag_timeout");
            }
            tokio::time::sleep(Duration::from_millis(NATIVE_DRAG_POLL_MS)).await;
        }
    }

    #[cfg(not(windows))]
    Ok(())
}

#[tauri::command]
pub async fn live2d_window_set_position(
    state: tauri::State<'_, DesktopLive2dState>,
    window: WebviewWindow,
    session_owner: String,
    runtime_generation: u64,
    x: i32,
    y: i32,
) -> Result<(), &'static str> {
    if !is_live2d_model_window(window.label()) {
        return Err("live2d.model_window_required");
    }
    if !(-MAX_DESKTOP_COORDINATE..=MAX_DESKTOP_COORDINATE).contains(&x)
        || !(-MAX_DESKTOP_COORDINATE..=MAX_DESKTOP_COORDINATE).contains(&y)
    {
        return Err("live2d.window_position_invalid");
    }
    let _lifecycle = state.lifecycle.lock().await;
    state.ensure_surface_runtime_current(&session_owner, runtime_generation)?;
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|_| "live2d.window_update_failed")
}

#[tauri::command]
pub async fn live2d_window_set_input_region(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    window: WebviewWindow,
    session_owner: String,
    runtime_generation: u64,
    region: Live2dWindowInputRegion,
) -> Result<(), &'static str> {
    if !is_live2d_model_window(window.label()) {
        return Err("live2d.model_window_required");
    }
    let _lifecycle = state.lifecycle.lock().await;
    state.ensure_surface_runtime_current(&session_owner, runtime_generation)?;
    let clip = region.to_clip_region()?;
    let full_clip = region.full_clip_region()?;
    let generation = state
        .input_region_generation
        .fetch_add(1, Ordering::SeqCst)
        .saturating_add(1);

    #[cfg(windows)]
    {
        let target_window = window.clone();
        let callback_session_owner = session_owner;
        window
            .with_webview(move |_| {
                let state = app.state::<DesktopLive2dState>();
                if state.input_region_generation.load(Ordering::SeqCst) != generation
                    || state
                        .ensure_surface_runtime_current(&callback_session_owner, runtime_generation)
                        .is_err()
                {
                    return;
                }
                if apply_window_clip_region(&target_window, &clip).is_err() {
                    let _ = apply_window_clip_region(&target_window, &full_clip);
                    eprintln!("YICHEN-LIVE2D-INPUT-REGION-FAILED");
                }
            })
            .map_err(|_| "live2d.input_region_failed")?;
    }

    #[cfg(not(windows))]
    {
        let _ = (app, clip, full_clip, generation);
    }
    Ok(())
}

#[tauri::command]
pub fn live2d_surface_set_geometry(
    window: WebviewWindow,
    geometry: Live2dBubbleGeometrySettings,
) -> Result<(), &'static str> {
    if window.label() != REPLY_WINDOW_LABEL {
        return Err("live2d.reply_window_required");
    }
    if !geometry.validate() {
        return Err("live2d.settings_invalid");
    }
    window
        .set_size(PhysicalSize::new(geometry.width, geometry.height))
        .map_err(|_| "live2d.window_resize_failed")?;
    window
        .set_position(PhysicalPosition::new(geometry.x, geometry.y))
        .map_err(|_| "live2d.window_position_failed")
}

#[tauri::command]
pub fn live2d_surface_geometry(
    window: WebviewWindow,
) -> Result<Live2dBubbleGeometrySettings, &'static str> {
    if !matches!(window.label(), REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL) {
        return Err("live2d.bubble_window_required");
    }
    bubble_geometry(&window)
}

#[tauri::command]
pub fn live2d_bubbles_geometry(app: AppHandle) -> Result<Live2dBubbleLayoutSettings, &'static str> {
    let reply = app
        .get_webview_window(REPLY_WINDOW_LABEL)
        .ok_or("live2d.window_unavailable")?;
    let status = app
        .get_webview_window(STATUS_WINDOW_LABEL)
        .ok_or("live2d.window_unavailable")?;
    Ok(Live2dBubbleLayoutSettings {
        reply: bubble_geometry(&reply)?,
        status: bubble_geometry(&status)?,
    })
}

fn bubble_geometry(window: &WebviewWindow) -> Result<Live2dBubbleGeometrySettings, &'static str> {
    let position = window
        .outer_position()
        .map_err(|_| "live2d.window_position_failed")?;
    let size = window
        .outer_size()
        .map_err(|_| "live2d.window_resize_failed")?;
    Ok(Live2dBubbleGeometrySettings {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    })
}

#[tauri::command]
pub fn live2d_surface_hide(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    window: WebviewWindow,
) -> Result<(), &'static str> {
    if !matches!(window.label(), REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL) {
        return Err("live2d.bubble_window_required");
    }
    if state.bubbles_editing.swap(false, Ordering::SeqCst) {
        update_bubble_editing(&app, &state, false)?;
    }
    window.hide().map_err(|_| "live2d.window_update_failed")
}

#[tauri::command]
pub fn live2d_bubbles_edit(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    active: bool,
) -> Result<(), &'static str> {
    state.bubbles_editing.store(active, Ordering::SeqCst);
    update_bubble_editing(&app, &state, active)
}

fn update_bubble_editing(
    app: &AppHandle,
    state: &DesktopLive2dState,
    active: bool,
) -> Result<(), &'static str> {
    let (reply_has_content, status_has_content) = {
        let replay = state
            .replay
            .lock()
            .map_err(|_| "live2d.state_unavailable")?;
        (replay.reply.is_some(), replay.status.is_some())
    };
    for (label, has_content) in [
        (REPLY_WINDOW_LABEL, reply_has_content),
        (STATUS_WINDOW_LABEL, status_has_content),
    ] {
        let window = app
            .get_webview_window(label)
            .ok_or("live2d.window_unavailable")?;
        if active {
            window.show().map_err(|_| "live2d.window_update_failed")?;
        }
        window
            .emit(SURFACE_EDIT_EVENT, active)
            .map_err(|_| "live2d.settings_delivery_failed")?;
        if !active && !has_content {
            window.hide().map_err(|_| "live2d.window_update_failed")?;
        }
    }
    if active {
        if let Some(reply) = app.get_webview_window(REPLY_WINDOW_LABEL) {
            let _ = reply.set_focus();
        }
    }
    Ok(())
}

#[tauri::command]
pub fn live2d_window_reset_position(app: AppHandle) -> Result<(), &'static str> {
    let window = app
        .get_webview_window(WINDOW_LABEL)
        .ok_or("live2d.window_unavailable")?;
    move_to_primary_bottom_right(&app, &window)
}

#[tauri::command]
pub fn live2d_window_control(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    control: Live2dWindowControl,
) -> Result<(), &'static str> {
    control.validate()?;
    let model_window = app.get_webview_window(WINDOW_LABEL);
    if model_window.is_none()
        && app.get_webview_window(REPLY_WINDOW_LABEL).is_none()
        && app.get_webview_window(STATUS_WINDOW_LABEL).is_none()
    {
        return Err("live2d.window_unavailable");
    }
    let message = Live2dWindowControlMessage {
        sequence: state
            .next_control_sequence
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1),
        control,
    };
    state
        .replay
        .lock()
        .map_err(|_| "live2d.state_unavailable")?
        .remember(&message);
    if let Some(model_window) = model_window {
        model_window
            .emit(CONTROL_EVENT, &message)
            .map_err(|_| "live2d.control_delivery_failed")?;
    }
    match &message.control {
        Live2dWindowControl::Reply { .. } => {
            let window = app
                .get_webview_window(REPLY_WINDOW_LABEL)
                .ok_or("live2d.window_unavailable")?;
            window.show().map_err(|_| "live2d.window_update_failed")?;
            window
                .emit(CONTROL_EVENT, &message)
                .map_err(|_| "live2d.control_delivery_failed")?;
        }
        Live2dWindowControl::Status { phase, text } => {
            let window = app
                .get_webview_window(STATUS_WINDOW_LABEL)
                .ok_or("live2d.window_unavailable")?;
            if (phase.is_none() || text.is_none()) && !state.bubbles_editing.load(Ordering::SeqCst)
            {
                window.hide().map_err(|_| "live2d.window_update_failed")?;
            } else {
                window.show().map_err(|_| "live2d.window_update_failed")?;
                window
                    .emit(CONTROL_EVENT, &message)
                    .map_err(|_| "live2d.control_delivery_failed")?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[tauri::command]
pub fn live2d_window_ready(
    app: AppHandle,
    state: tauri::State<'_, DesktopLive2dState>,
    window: WebviewWindow,
) -> Result<(), &'static str> {
    if !is_live2d_window(window.label()) || !state.desired_enabled.load(Ordering::SeqCst) {
        return Err("live2d.window_required");
    }
    let settings = state.settings_snapshot()?;
    window
        .emit(SETTINGS_EVENT, &settings)
        .map_err(|_| "live2d.settings_delivery_failed")?;
    let snapshots = state
        .replay
        .lock()
        .map_err(|_| "live2d.state_unavailable")?
        .snapshots(state.bubble_duration_ms.load(Ordering::SeqCst));
    for message in snapshots {
        window
            .emit(CONTROL_EVENT, &message)
            .map_err(|_| "live2d.control_delivery_failed")?;
    }
    if matches!(window.label(), REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL) {
        let _ = window.emit(
            SURFACE_EDIT_EVENT,
            state.bubbles_editing.load(Ordering::SeqCst),
        );
    }
    if window.label() == WINDOW_LABEL {
        let _ = app.emit_to("main", READY_EVENT, ());
    }
    Ok(())
}

async fn close_window(app: &AppHandle) -> Result<(), &'static str> {
    let mut failed = false;
    for label in [WINDOW_LABEL, REPLY_WINDOW_LABEL, STATUS_WINDOW_LABEL] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.hide();
            if window.close().is_err() {
                failed = true;
            }
        }
    }
    if failed {
        return Err("live2d.window_close_failed");
    }
    let started = Instant::now();
    loop {
        if [WINDOW_LABEL, REPLY_WINDOW_LABEL, STATUS_WINDOW_LABEL]
            .into_iter()
            .all(|label| app.get_webview_window(label).is_none())
        {
            return Ok(());
        }
        if started.elapsed() >= Duration::from_millis(WINDOW_CLOSE_TIMEOUT_MS) {
            return Err("live2d.window_close_timeout");
        }
        tokio::time::sleep(Duration::from_millis(WINDOW_CLOSE_POLL_MS)).await;
    }
}

async fn close_bubble_windows(app: &AppHandle) -> Result<(), &'static str> {
    let mut failed = false;
    for label in [REPLY_WINDOW_LABEL, STATUS_WINDOW_LABEL] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.hide();
            if window.close().is_err() {
                failed = true;
            }
        }
    }
    if failed {
        return Err("live2d.window_close_failed");
    }
    let started = Instant::now();
    loop {
        if [REPLY_WINDOW_LABEL, STATUS_WINDOW_LABEL]
            .into_iter()
            .all(|label| app.get_webview_window(label).is_none())
        {
            return Ok(());
        }
        if started.elapsed() >= Duration::from_millis(WINDOW_CLOSE_TIMEOUT_MS) {
            return Err("live2d.window_close_timeout");
        }
        tokio::time::sleep(Duration::from_millis(WINDOW_CLOSE_POLL_MS)).await;
    }
}

fn is_live2d_window(label: &str) -> bool {
    matches!(
        label,
        WINDOW_LABEL | REPLY_WINDOW_LABEL | STATUS_WINDOW_LABEL
    )
}

fn require_lifecycle_owner<R: Runtime>(caller: &Webview<R>) -> Result<(), &'static str> {
    if !is_main_renderer(caller) {
        return Err("live2d.lifecycle_owner_window_required");
    }
    Ok(())
}

fn is_live2d_model_window(label: &str) -> bool {
    label == WINDOW_LABEL
}

#[derive(Clone, Copy)]
enum BubbleKind {
    Reply,
    Status,
}

fn ensure_bubble_window(
    app: &AppHandle,
    label: &'static str,
    surface: &'static str,
    width: f64,
    height: f64,
    always_on_top: bool,
) -> Result<WebviewWindow, &'static str> {
    if let Some(window) = app.get_webview_window(label) {
        window
            .set_resizable(false)
            .map_err(|_| "live2d.window_update_failed")?;
        return Ok(window);
    }
    crate::webview2::prepare_creation()?;
    let builder = WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::App(format!("index.html?yichen-live2d-bubble={surface}").into()),
    )
    .title(if surface == "reply" {
        "易辰 AI 形象对话气泡"
    } else {
        "易辰 AI 形象状态气泡"
    })
    .inner_size(width, height)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .decorations(false)
    .shadow(false)
    .transparent(true)
    .always_on_top(always_on_top)
    .skip_taskbar(true)
    .focused(false)
    .visible(false);
    let window = builder.build().map_err(|_| "live2d.window_create_failed")?;
    if let Err(error) = crate::webview2::check_created_webview(window.as_ref()) {
        let _ = window.close();
        return Err(error);
    }
    move_bubble_to_default(
        app,
        &window,
        if surface == "reply" {
            BubbleKind::Reply
        } else {
            BubbleKind::Status
        },
    )?;
    Ok(window)
}

fn apply_bubble_geometry(
    app: &AppHandle,
    window: &WebviewWindow,
    geometry: Option<&Live2dBubbleGeometrySettings>,
    kind: BubbleKind,
) -> Result<(), &'static str> {
    let Some(geometry) = geometry else {
        return Ok(());
    };
    if !geometry.validate() {
        return Err("live2d.settings_invalid");
    }
    let monitor_available = app
        .available_monitors()
        .map_err(|_| "live2d.primary_monitor_unavailable")?
        .iter()
        .any(|monitor| {
            let area = monitor.work_area();
            let right = area
                .position
                .x
                .saturating_add(i32::try_from(area.size.width).unwrap_or(i32::MAX));
            let bottom = area
                .position
                .y
                .saturating_add(i32::try_from(area.size.height).unwrap_or(i32::MAX));
            geometry.x < right
                && geometry.y < bottom
                && geometry.x.saturating_add(64) > area.position.x
                && geometry.y.saturating_add(48) > area.position.y
        });
    if !monitor_available {
        return move_bubble_to_default(app, window, kind);
    }
    if matches!(kind, BubbleKind::Reply) {
        window
            .set_size(PhysicalSize::new(geometry.width, geometry.height))
            .map_err(|_| "live2d.window_resize_failed")?;
    }
    window
        .set_position(PhysicalPosition::new(geometry.x, geometry.y))
        .map_err(|_| "live2d.window_position_failed")
}

fn move_bubble_to_default(
    app: &AppHandle,
    window: &WebviewWindow,
    kind: BubbleKind,
) -> Result<(), &'static str> {
    let monitor = app
        .primary_monitor()
        .map_err(|_| "live2d.primary_monitor_unavailable")?
        .ok_or("live2d.primary_monitor_unavailable")?;
    let area = monitor.work_area();
    let size = window
        .outer_size()
        .map_err(|_| "live2d.window_position_failed")?;
    let width = i32::try_from(size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(size.height).unwrap_or(i32::MAX);
    let right = area
        .position
        .x
        .saturating_add(i32::try_from(area.size.width).unwrap_or(i32::MAX));
    let bottom = area
        .position
        .y
        .saturating_add(i32::try_from(area.size.height).unwrap_or(i32::MAX));
    let (x, y) = match kind {
        BubbleKind::Reply => (
            right.saturating_sub(width).saturating_sub(470),
            bottom.saturating_sub(height).saturating_sub(80),
        ),
        BubbleKind::Status => (
            right.saturating_sub(width).saturating_sub(470),
            bottom.saturating_sub(height).saturating_sub(316),
        ),
    };
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|_| "live2d.window_position_failed")
}

fn desired_window_size(
    app: &AppHandle,
    requested_scale: f64,
) -> Result<LogicalSize<f64>, &'static str> {
    let monitor = app
        .primary_monitor()
        .map_err(|_| "live2d.primary_monitor_unavailable")?
        .ok_or("live2d.primary_monitor_unavailable")?;
    let area = monitor.work_area();
    Ok(desired_window_size_for_work_area(
        area.size.width,
        area.size.height,
        monitor.scale_factor(),
        requested_scale,
    ))
}

fn desired_window_size_for_work_area(
    area_width: u32,
    area_height: u32,
    scale_factor: f64,
    requested_scale: f64,
) -> LogicalSize<f64> {
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let physical_margin = u32::try_from(EDGE_MARGIN.saturating_mul(2)).unwrap_or_default();
    let available_width =
        f64::from(area_width.saturating_sub(physical_margin).max(1)) / scale_factor;
    let available_height =
        f64::from(area_height.saturating_sub(physical_margin).max(1)) / scale_factor;
    let work_area_scale = (available_width / WINDOW_WIDTH)
        .min(available_height / WINDOW_HEIGHT)
        .max(f64::MIN_POSITIVE);
    let requested_scale = if requested_scale.is_finite() {
        requested_scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        MIN_SCALE
    };
    let effective_scale = requested_scale.min(work_area_scale);
    LogicalSize::new(
        WINDOW_WIDTH * effective_scale,
        WINDOW_HEIGHT * effective_scale,
    )
}

fn resize_for_scale(
    app: &AppHandle,
    window: &WebviewWindow,
    requested_scale: f64,
) -> Result<(), &'static str> {
    let old_position = window
        .outer_position()
        .map_err(|_| "live2d.window_resize_failed")?;
    let old_size = window
        .outer_size()
        .map_err(|_| "live2d.window_resize_failed")?;
    let old_right = old_position
        .x
        .saturating_add(i32::try_from(old_size.width).unwrap_or(i32::MAX));
    let old_bottom = old_position
        .y
        .saturating_add(i32::try_from(old_size.height).unwrap_or(i32::MAX));
    let monitor = window
        .current_monitor()
        .map_err(|_| "live2d.primary_monitor_unavailable")?
        .or_else(|| app.primary_monitor().ok().flatten())
        .ok_or("live2d.primary_monitor_unavailable")?;
    let area = monitor.work_area();
    let desired_size = desired_window_size_for_work_area(
        area.size.width,
        area.size.height,
        monitor.scale_factor(),
        requested_scale,
    );
    let desired_physical_width = (desired_size.width * monitor.scale_factor()).round() as u32;
    let desired_physical_height = (desired_size.height * monitor.scale_factor()).round() as u32;
    if old_size.width.abs_diff(desired_physical_width) <= 1
        && old_size.height.abs_diff(desired_physical_height) <= 1
    {
        return Ok(());
    }
    window
        .set_size(desired_size)
        .map_err(|_| "live2d.window_resize_failed")?;
    let new_size = window
        .outer_size()
        .map_err(|_| "live2d.window_resize_failed")?;
    let width = i32::try_from(new_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(new_size.height).unwrap_or(i32::MAX);
    let area_right = area
        .position
        .x
        .saturating_add(i32::try_from(area.size.width).unwrap_or(i32::MAX));
    let area_bottom = area
        .position
        .y
        .saturating_add(i32::try_from(area.size.height).unwrap_or(i32::MAX));
    let x = clamp_axis(
        old_right.saturating_sub(width),
        area.position.x,
        area_right.saturating_sub(width),
    );
    let y = clamp_axis(
        old_bottom.saturating_sub(height),
        area.position.y,
        area_bottom.saturating_sub(height),
    );
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|_| "live2d.window_resize_failed")
}

fn move_to_primary_bottom_right(
    app: &AppHandle,
    window: &WebviewWindow,
) -> Result<(), &'static str> {
    let monitor = app
        .primary_monitor()
        .map_err(|_| "live2d.primary_monitor_unavailable")?
        .ok_or("live2d.primary_monitor_unavailable")?;
    let area = monitor.work_area();
    let window_size = window
        .outer_size()
        .map_err(|_| "live2d.window_position_failed")?;
    let width = i32::try_from(window_size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(window_size.height).unwrap_or(i32::MAX);
    let area_width = i32::try_from(area.size.width).unwrap_or(i32::MAX);
    let area_height = i32::try_from(area.size.height).unwrap_or(i32::MAX);
    let x_offset = area_width
        .saturating_sub(width)
        .saturating_sub(EDGE_MARGIN)
        .max(0);
    let y_offset = area_height
        .saturating_sub(height)
        .saturating_sub(EDGE_MARGIN)
        .max(0);
    let x = area.position.x.saturating_add(x_offset);
    let y = area.position.y.saturating_add(y_offset);
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|_| "live2d.window_position_failed")
}

fn clamp_axis(desired: i32, minimum: i32, maximum: i32) -> i32 {
    if maximum <= minimum {
        minimum
    } else {
        desired.clamp(minimum, maximum)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use super::{
        DesktopLive2dState, Live2dActivityBindingSettings, Live2dActivityBindingsSettings,
        Live2dBubbleGeometrySettings, Live2dBubbleLayoutSettings, Live2dControlReplay,
        Live2dWindowControl, Live2dWindowControlMessage, Live2dWindowInputRect,
        Live2dWindowInputRegion, Live2dWindowSettings, clamp_axis, default_live2d_model_id,
        desired_window_size_for_work_area, is_live2d_model_window, require_lifecycle_owner,
    };

    fn control_message(sequence: u64, control: Live2dWindowControl) -> Live2dWindowControlMessage {
        Live2dWindowControlMessage { sequence, control }
    }

    fn binding(
        motion_group: &str,
        motion_index: usize,
        expression: &str,
    ) -> Live2dActivityBindingSettings {
        Live2dActivityBindingSettings {
            motion_group: motion_group.to_owned(),
            motion_index,
            expression: expression.to_owned(),
        }
    }

    fn valid_settings() -> Live2dWindowSettings {
        Live2dWindowSettings {
            enabled: true,
            model_id: default_live2d_model_id(),
            runtime_model_path: None,
            runtime_session_owner: Some("native:1".to_owned()),
            runtime_generation: 1,
            always_on_top: true,
            quality: "low".to_owned(),
            scale: 1.0,
            reply_bubble_geometry: Some(Live2dBubbleGeometrySettings {
                x: 100,
                y: 120,
                width: 420,
                height: 220,
            }),
            status_bubble_geometry: None,
            bubble_font_size: 14.0,
            bubble_font_style: "system".to_owned(),
            bubble_opacity: 0.92,
            bubble_border_color: "#78c8ed".to_owned(),
            bubble_background_color: "#f7fbff".to_owned(),
            bubble_duration_ms: 120_000,
            idle_motion: true,
            pointer_tracking: false,
            reply_motion: true,
            text_lip_sync: true,
            lip_sync_strength: 0.7,
            expression: "auto".to_owned(),
            activity_bindings: Live2dActivityBindingsSettings {
                processing: binding("Idle", 0, "none"),
                thinking: binding("Idle", 2, "none"),
                tool: binding("Idle", 6, "none"),
                reply: binding("TapBody", 0, "none"),
            },
        }
    }

    #[test]
    fn lifecycle_owner_and_generation_reject_late_operations() {
        let state = DesktopLive2dState::default();
        let first_owner = state.begin_lifecycle_owner();
        assert_eq!(state.claim_lifecycle(first_owner, 1), Ok(()));
        assert_eq!(state.ensure_lifecycle_current(first_owner, 1), Ok(()));

        let second_owner = state.begin_lifecycle_owner();
        assert_ne!(first_owner, second_owner);
        assert_eq!(
            state.ensure_lifecycle_current(first_owner, 1),
            Err("live2d.lifecycle_superseded")
        );
        assert_eq!(
            state.claim_lifecycle(first_owner, 2),
            Err("live2d.lifecycle_superseded")
        );
        assert_eq!(state.claim_lifecycle(second_owner, 1), Ok(()));
        assert_eq!(
            state.claim_lifecycle(second_owner, 1),
            Err("live2d.lifecycle_superseded")
        );
        assert_eq!(state.claim_lifecycle(second_owner, 2), Ok(()));
    }

    #[test]
    fn surface_runtime_identity_rejects_disable_and_stale_generations() {
        let state = DesktopLive2dState::default();
        let first_owner = state.begin_lifecycle_owner();
        assert_eq!(state.claim_lifecycle(first_owner, 1), Ok(()));
        let first = valid_settings();
        state.remember_settings(&first).expect("remember first");
        state.desired_enabled.store(true, Ordering::SeqCst);
        state.remember_window_owner(first_owner, 1);
        assert_eq!(state.ensure_surface_runtime_current("native:1", 1), Ok(()));

        state.desired_enabled.store(false, Ordering::SeqCst);
        assert_eq!(
            state.ensure_surface_runtime_current("native:1", 1),
            Err("live2d.surface_runtime_superseded")
        );

        let second_owner = state.begin_lifecycle_owner();
        assert_eq!(state.claim_lifecycle(second_owner, 1), Ok(()));
        let mut second = valid_settings();
        second.runtime_session_owner = Some("native:2".to_owned());
        second.runtime_generation = 2;
        state.remember_settings(&second).expect("remember second");
        state.desired_enabled.store(true, Ordering::SeqCst);
        state.remember_window_owner(second_owner, 1);
        assert_eq!(
            state.ensure_surface_runtime_current("native:1", 1),
            Err("live2d.surface_runtime_superseded")
        );
        assert_eq!(state.ensure_surface_runtime_current("native:2", 2), Ok(()));

        assert_eq!(state.claim_lifecycle(second_owner, 2), Ok(()));
        assert_eq!(
            state.ensure_surface_runtime_current("native:2", 2),
            Err("live2d.surface_runtime_superseded")
        );
    }

    #[test]
    fn closed_detail_preserves_the_exact_surface_runtime_identity() {
        let state = DesktopLive2dState::default();
        let settings = valid_settings();
        state
            .remember_settings(&settings)
            .expect("remember settings");
        let detail = state.closed_detail().expect("closed detail");
        assert_eq!(detail.session_owner, "native:1");
        assert_eq!(detail.runtime_generation, 1);

        let mut invalid = settings;
        invalid.runtime_session_owner = None;
        state
            .remember_settings(&invalid)
            .expect("remember invalid settings");
        assert!(state.closed_detail().is_none());
    }

    #[test]
    fn model_and_shared_bubble_generations_keep_the_same_surface_identity_current() {
        let state = DesktopLive2dState::default();
        let owner = state.begin_lifecycle_owner();
        let mut settings = valid_settings();
        settings.runtime_session_owner = Some("native:shared".to_owned());
        settings.runtime_generation = 9;

        assert_eq!(state.claim_lifecycle(owner, 1), Ok(()));
        state
            .remember_settings(&settings)
            .expect("remember shared bubble settings");
        state.desired_enabled.store(true, Ordering::SeqCst);
        state.remember_window_owner(owner, 1);
        assert_eq!(
            state.ensure_surface_runtime_current("native:shared", 9),
            Ok(())
        );

        assert_eq!(state.claim_lifecycle(owner, 2), Ok(()));
        assert_eq!(
            state.ensure_surface_runtime_current("native:shared", 9),
            Err("live2d.surface_runtime_superseded")
        );
        state
            .remember_settings(&settings)
            .expect("remember model settings");
        state.desired_enabled.store(true, Ordering::SeqCst);
        state.remember_window_owner(owner, 2);
        assert_eq!(
            state.ensure_surface_runtime_current("native:shared", 9),
            Ok(())
        );

        assert_eq!(state.claim_lifecycle(owner, 3), Ok(()));
        state
            .remember_settings(&settings)
            .expect("remember updated shared bubble settings");
        state.desired_enabled.store(true, Ordering::SeqCst);
        state.remember_window_owner(owner, 3);
        assert_eq!(
            state.ensure_surface_runtime_current("native:shared", 9),
            Ok(())
        );
    }

    #[test]
    fn shared_bubble_close_invalidates_surface_identity_and_pending_input_region() {
        let state = DesktopLive2dState::default();
        let owner = state.begin_lifecycle_owner();
        assert_eq!(state.claim_lifecycle(owner, 1), Ok(()));
        let settings = valid_settings();
        state
            .remember_settings(&settings)
            .expect("remember settings");
        state.desired_enabled.store(true, Ordering::SeqCst);
        state.remember_window_owner(owner, 1);
        let input_generation = state.input_region_generation.load(Ordering::SeqCst);

        state.invalidate_surface_runtime();

        assert!(!state.desired_enabled.load(Ordering::SeqCst));
        assert_eq!(state.window_owner.load(Ordering::SeqCst), 0);
        assert_eq!(state.window_owner_generation.load(Ordering::SeqCst), 0);
        assert_eq!(
            state.input_region_generation.load(Ordering::SeqCst),
            input_generation.saturating_add(1)
        );
        assert_eq!(
            state.ensure_surface_runtime_current("native:1", 1),
            Err("live2d.surface_runtime_superseded")
        );
    }

    #[test]
    fn lifecycle_owner_commands_are_scoped_to_the_main_renderer() {
        let app = tauri::test::mock_app();
        let (main, child) = crate::ipc_caller::mock_main_with_child(&app);
        assert_eq!(require_lifecycle_owner(main.as_ref()), Ok(()));
        assert_eq!(
            require_lifecycle_owner(&child),
            Err("live2d.lifecycle_owner_window_required")
        );
        let model = tauri::WebviewWindowBuilder::new(&app, "live2d", Default::default())
            .build()
            .expect("independent model window");
        assert_eq!(
            require_lifecycle_owner(model.as_ref()),
            Err("live2d.lifecycle_owner_window_required")
        );
    }

    #[test]
    fn settings_reject_out_of_range_renderer_values() {
        let mut settings = valid_settings();
        assert!(settings.validate().is_ok());
        settings.scale = 4.5;
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.scale = 1.25;
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.scale = 1.0;
        settings
            .reply_bubble_geometry
            .as_mut()
            .expect("geometry")
            .width = 100;
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings
            .reply_bubble_geometry
            .as_mut()
            .expect("geometry")
            .width = 420;
        settings.bubble_opacity = 0.1;
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.bubble_opacity = 0.92;
        settings.activity_bindings.thinking.motion_index = 9;
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.activity_bindings.thinking.motion_index = 2;
        settings.runtime_generation = 0;
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.runtime_session_owner = None;
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn settings_round_trip_hiyori_and_reject_unknown_models() {
        let settings = valid_settings();
        let mut value = serde_json::to_value(&settings).expect("serialize settings");
        assert_eq!(value["modelId"], "hiyori");

        value["modelId"] = serde_json::json!("unknown-model");
        let unknown: Live2dWindowSettings =
            serde_json::from_value(value.clone()).expect("deserialize unknown model");
        assert_eq!(unknown.validate(), Err("live2d.settings_invalid"));

        value
            .as_object_mut()
            .expect("settings object")
            .remove("modelId");
        let migrated: Live2dWindowSettings =
            serde_json::from_value(value).expect("deserialize legacy settings");
        assert_eq!(migrated.model_id, "hiyori");
        assert!(migrated.validate().is_ok());
    }

    #[test]
    fn settings_accept_only_native_managed_live2d_resource_urls() {
        let mut settings = valid_settings();
        settings.model_id = "managed.custom-hiyori".to_owned();
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.runtime_model_path = Some(
            "http://yichen-avatar.localhost/live2d/custom%2Dhiyori/model.model3.json".to_owned(),
        );
        assert!(settings.validate().is_ok());
        settings.runtime_model_path = Some("file:///C:/Users/example/model.model3.json".to_owned());
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
        settings.runtime_model_path =
            Some("http://yichen-avatar.localhost/live2d/other/model.model3.json".to_owned());
        assert_eq!(settings.validate(), Err("live2d.settings_invalid"));
    }

    #[test]
    fn ready_settings_snapshot_keeps_the_latest_complete_model_selection() {
        let state = DesktopLive2dState::default();
        assert_eq!(
            state
                .settings_snapshot()
                .expect_err("settings are not cached"),
            "live2d.settings_unavailable"
        );
        let mut first = valid_settings();
        first.quality = "balanced".to_owned();
        state
            .remember_settings(&first)
            .expect("cache first settings");
        let mut latest = first.clone();
        latest.quality = "high".to_owned();
        latest.scale = 2.0;
        state
            .remember_settings(&latest)
            .expect("cache latest settings");

        let replayed = state.settings_snapshot().expect("replay settings");
        assert_eq!(replayed.model_id, "hiyori");
        assert_eq!(replayed.quality, "high");
        assert_eq!(replayed.scale, 2.0);
    }

    #[test]
    fn joint_bubble_layout_uses_one_reply_and_status_payload() {
        let geometry = Live2dBubbleGeometrySettings {
            x: 100,
            y: 120,
            width: 420,
            height: 220,
        };
        let value = serde_json::to_value(Live2dBubbleLayoutSettings {
            reply: geometry.clone(),
            status: geometry,
        })
        .expect("serialize bubble layout");
        assert_eq!(value["reply"]["x"], 100);
        assert_eq!(value["status"]["height"], 220);
    }

    #[test]
    fn scale_is_capped_to_monitor_work_area_before_allocating_the_webview() {
        let size = desired_window_size_for_work_area(3_840, 2_160, 1.0, 4.0);
        assert!(size.width < 1_500.0);
        assert!((size.height - 2_136.0).abs() < 0.001);

        let high_dpi = desired_window_size_for_work_area(3_840, 2_160, 1.5, 4.0);
        assert!((high_dpi.height - 1_424.0).abs() < 0.001);

        let doubled = desired_window_size_for_work_area(3_840, 2_160, 1.0, 2.0);
        assert_eq!(doubled.width, 880.0);
        assert_eq!(doubled.height, 1_280.0);
    }

    #[test]
    fn tiny_work_areas_do_not_force_the_minimum_scale_or_panic_on_clamp() {
        let size = desired_window_size_for_work_area(200, 160, 2.0, 4.0);
        assert!(size.width > 0.0);
        assert!(size.height > 0.0);
        assert!(size.width * 2.0 <= 176.0);
        assert!(size.height * 2.0 <= 136.0);
        assert_eq!(clamp_axis(50, 100, 80), 100);
    }

    #[test]
    fn input_regions_are_scoped_to_the_model_window_and_reject_empty_masks() {
        assert!(is_live2d_model_window("live2d"));
        assert!(!is_live2d_model_window("live2d-reply"));
        assert!(!is_live2d_model_window("live2d-status"));
        assert!(!is_live2d_model_window("main"));

        let empty = Live2dWindowInputRegion {
            surface_width: 440,
            surface_height: 640,
            visible_rects: Vec::new(),
        };
        assert_eq!(empty.to_clip_region(), Err("live2d.input_region_invalid"));

        let model = Live2dWindowInputRegion {
            surface_width: 440,
            surface_height: 640,
            visible_rects: vec![Live2dWindowInputRect {
                x: 100,
                y: 50,
                width: 240,
                height: 590,
            }],
        };
        assert!(
            !model
                .to_clip_region()
                .expect("model region")
                .is_full_surface()
        );
        assert!(
            model
                .full_clip_region()
                .expect("full fallback")
                .is_full_surface()
        );
    }

    #[test]
    fn controls_are_limited_to_bundled_model_capabilities() {
        assert!(
            Live2dWindowControl::Status {
                phase: Some("tool".to_owned()),
                text: Some("正在调用工具".to_owned()),
            }
            .validate()
            .is_ok()
        );
        assert!(
            Live2dWindowControl::Motion {
                group: "Idle".to_owned(),
                index: Some(2),
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            Live2dWindowControl::Motion {
                group: "Idle".to_owned(),
                index: Some(9),
            }
            .validate(),
            Err("live2d.control_invalid")
        );
        assert_eq!(
            Live2dWindowControl::Motion {
                group: "Tap".to_owned(),
                index: Some(0),
            }
            .validate(),
            Err("live2d.control_invalid")
        );
        assert!(
            Live2dWindowControl::Motion {
                group: "TapBody".to_owned(),
                index: None,
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            Live2dWindowControl::Motion {
                group: "Unknown".to_owned(),
                index: None,
            }
            .validate(),
            Err("live2d.control_invalid")
        );
        assert!(
            Live2dWindowControl::Cue {
                cue: "thinking".to_owned(),
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            Live2dWindowControl::Cue {
                cue: "unknown".to_owned(),
            }
            .validate(),
            Err("live2d.control_invalid")
        );
    }

    #[test]
    fn ready_replay_keeps_latest_reply_and_status_independently() {
        let mut replay = Live2dControlReplay::default();
        replay.remember(&control_message(
            1,
            Live2dWindowControl::Reply {
                text: "partial".to_owned(),
                animate: true,
            },
        ));
        replay.remember(&control_message(
            2,
            Live2dWindowControl::Status {
                phase: Some("thinking".to_owned()),
                text: Some("thinking".to_owned()),
            },
        ));
        replay.remember(&control_message(
            3,
            Live2dWindowControl::Reply {
                text: "partial reply".to_owned(),
                animate: false,
            },
        ));
        let snapshots = replay.snapshots(120_000);
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[0].sequence, 2);
        assert!(matches!(
            snapshots[0].control,
            Live2dWindowControl::Status { .. }
        ));
        assert_eq!(snapshots[1].sequence, 3);
        assert!(
            matches!(&snapshots[1].control, Live2dWindowControl::Reply { text, animate: true } if text == "partial reply")
        );
        replay.reply.as_mut().expect("cached reply").received_at =
            Instant::now() - Duration::from_millis(120_001);
        let expired = replay.snapshots(120_000);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].sequence, 2);
        assert!(matches!(
            expired[0].control,
            Live2dWindowControl::Status { .. }
        ));
        replay.clear();
        assert_eq!(replay.snapshots(120_000).len(), 0);
    }

    #[test]
    fn control_fields_accept_the_frontend_camel_case_contract() {
        let status: Live2dWindowControl = serde_json::from_value(serde_json::json!({
            "kind": "status",
            "phase": "thinking",
            "text": "正在思考",
        }))
        .expect("status control should deserialize");
        assert!(status.validate().is_ok());

        let fixed_mouth: Live2dWindowControl = serde_json::from_value(serde_json::json!({
            "kind": "fixedMouth",
            "open": true,
        }))
        .expect("fixed-mouth control should deserialize");
        assert!(fixed_mouth.validate().is_ok());
    }
}
