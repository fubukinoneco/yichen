use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};

use crate::ipc_caller::is_main_renderer;

#[cfg(windows)]
mod windows;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WakeSnapshot {
    pub session_id: String,
    pub phase: String,
    pub microphone_released: bool,
    pub code: Option<String>,
}

impl WakeSnapshot {
    fn starting(session_id: String) -> Self {
        Self { session_id, phase: "starting".into(), microphone_released: false, code: None }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WakeProbe {
    available: bool,
    platform: String,
    languages: Vec<String>,
    code: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WakeCueAudio { wav_base64: String, provenance: String }

struct ActiveWake {
    person_id: String,
    epoch: String,
    #[cfg(windows)]
    process: windows::WakeProcess,
}

#[derive(Default)]
struct RendererLifetime {
    installed: AtomicBool,
    available: AtomicBool,
    recoverable: AtomicBool,
    generation: AtomicU64,
}

impl RendererLifetime {
    fn installed(&self) {
        self.installed.store(true, Ordering::Release);
        self.available.store(true, Ordering::Release);
    }

    fn invalidate(&self) {
        self.available.store(false, Ordering::Release);
        self.recoverable.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn command_from_renderer(&self) {
        // An authenticated command proves the formerly unresponsive renderer resumed.
        if self.recoverable.swap(false, Ordering::AcqRel) { self.available.store(true, Ordering::Release); }
    }

    fn generation(&self) -> Result<u64, &'static str> {
        if !self.installed.load(Ordering::Acquire) || !self.available.load(Ordering::Acquire) {
            return Err("speech.wake_lifecycle_unavailable");
        }
        Ok(self.generation.load(Ordering::Acquire))
    }

    fn owns(&self, generation: u64) -> bool {
        self.available.load(Ordering::Acquire) && self.generation.load(Ordering::Acquire) == generation
    }
}

#[derive(Default)]
pub(crate) struct VoiceWakeState {
    active: Mutex<Option<ActiveWake>>,
    cues: Mutex<BTreeMap<String, WakeCueAudio>>,
    renderer: Arc<RendererLifetime>,
}

impl VoiceWakeState {
    pub(crate) fn stop_all(&self) -> Result<(), &'static str> {
        let mut active = self.active.lock().map_err(|_| "speech.wake_state_unavailable")?;
        #[cfg(windows)]
        if let Some(session) = active.as_ref() { session.process.stop()?; }
        *active = None;
        Ok(())
    }

    fn start(&self, person_id: &str, epoch: &str, request: &WakeStartRequest,
        closed: impl Fn(WakeSnapshot) + Send + 'static) -> Result<WakeSnapshot, &'static str> {
        validate_start(request)?;
        #[cfg(windows)]
        {
            self.renderer.command_from_renderer();
            let generation = self.renderer.generation()?;
            let mut active = self.active.lock().map_err(|_| "speech.wake_state_unavailable")?;
            if let Some(session) = active.as_ref() {
                if !session.process.poll()?.microphone_released { return Err("speech.capture_already_active"); }
            }
            let process = windows::WakeProcess::start(format!("wake-{}", crate::ipc::random_hex(16)?), request.keyword.trim(), &request.language,
                Arc::clone(&self.renderer), generation, closed)?;
            let snapshot = process.poll()?;
            *active = Some(ActiveWake { person_id: person_id.into(), epoch: epoch.into(), process });
            Ok(snapshot)
        }
        #[cfg(not(windows))]
        { let _ = (person_id, epoch, closed); Err("speech.wake_platform_unsupported") }
    }

    fn session(&self, person_id: &str, epoch: &str, id: &str, stop: bool) -> Result<WakeSnapshot, &'static str> {
        if !valid_session_id(id) { return Err("speech.wake_session_invalid"); }
        let active = self.active.lock().map_err(|_| "speech.wake_state_unavailable")?;
        let session = active.as_ref().ok_or("speech.wake_session_unavailable")?;
        if session.person_id != person_id || session.epoch != epoch { return Err("speech.wake_identity_changed"); }
        #[cfg(windows)]
        {
            if session.process.session_id != id { return Err("speech.wake_session_unavailable"); }
            if stop { session.process.stop() } else { session.process.poll() }
        }
        #[cfg(not(windows))]
        { let _ = stop; Err("speech.wake_platform_unsupported") }
    }

    fn cue(&self, cue: &str) -> Result<WakeCueAudio, &'static str> {
        if !matches!(cue, "here" | "please") { return Err("speech.cue_input_invalid"); }
        let mut cues = self.cues.lock().map_err(|_| "speech.cue_store_failed")?;
        if let Some(audio) = cues.get(cue) { return Ok(audio.clone()); }
        #[cfg(windows)]
        {
            let value = windows::run_host(serde_json::json!({"action": "cue", "cue": cue}))?;
            let audio: WakeCueAudio = serde_json::from_value(value).map_err(|_| "speech.cue_output_invalid")?;
            if audio.wav_base64.is_empty() || audio.wav_base64.len() > 2 * 1024 * 1024 || audio.provenance != "local_system_voice_not_redistributed" {
                return Err("speech.cue_output_invalid");
            }
            cues.insert(cue.into(), audio.clone());
            Ok(audio)
        }
        #[cfg(not(windows))]
        { let _ = &mut cues; Err("speech.wake_platform_unsupported") }
    }
}

pub(crate) fn install_main_lifecycle(app: &AppHandle) {
    #[cfg(windows)]
    if let Some(main) = app.get_webview("main").filter(is_main_renderer) {
        let renderer = Arc::clone(&app.state::<VoiceWakeState>().renderer);
        let _ = main.with_webview(move |webview| {
            let changed_renderer = Arc::clone(&renderer);
            if yichen_webview_native::install_main_webview_lifecycle_guard(&webview.controller(), move |event| {
                // COM callbacks only invalidate atomics; the native owner performs kill/wait.
                match event {
                    yichen_webview_native::MainWebviewLifecycle::NavigationStarted
                    | yichen_webview_native::MainWebviewLifecycle::ProcessFailed => changed_renderer.invalidate(),
                    yichen_webview_native::MainWebviewLifecycle::RendererUnresponsive => {
                        changed_renderer.invalidate();
                        changed_renderer.recoverable.store(true, Ordering::Release);
                    }
                    yichen_webview_native::MainWebviewLifecycle::NavigationCompleted { success } => {
                        changed_renderer.recoverable.store(false, Ordering::Release);
                        changed_renderer.available.store(success, Ordering::Release);
                    }
                }
            }).is_ok() { renderer.installed(); }
        });
    }
    #[cfg(not(windows))]
    let _ = app;
}

pub(crate) fn main_webview_destroyed(app: &AppHandle) {
    app.state::<VoiceWakeState>().renderer.invalidate();
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmptyRequest {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WakeStartRequest { keyword: String, language: String, enabled: bool }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WakeSessionRequest { session_id: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WakeCueRequest { cue: String }

fn validate_start(request: &WakeStartRequest) -> Result<(), &'static str> {
    if !request.enabled { return Err("speech.wake_not_enabled"); }
    let keyword = request.keyword.trim();
    if keyword.is_empty() || keyword.chars().count() > 64 || keyword.chars().any(char::is_control) {
        return Err("speech.wake_word_invalid");
    }
    if !matches!(request.language.as_str(), "zh-CN" | "en-US" | "ja-JP") { return Err("speech.wake_language_unavailable"); }
    Ok(())
}

fn valid_session_id(value: &str) -> bool {
    value.strip_prefix("wake-").is_some_and(|suffix| suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn validate_request<T>(caller: &Webview, request: &CommandEnvelope<T>, expected: &str) -> Result<(), &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if !is_main_renderer(caller) { return Err("speech.local_window_required"); }
    if request.command != expected { return Err("desktop.invalid_command_name"); }
    Ok(())
}

fn reply<T, R>(request: CommandEnvelope<T>, result: R) -> Result<CommandResponseEnvelope<R>, &'static str> {
    let trace = request.trace.child(crate::ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result).map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) async fn speech_wake_probe(app: AppHandle, caller: Webview, request: CommandEnvelope<EmptyRequest>) -> Result<CommandResponseEnvelope<WakeProbe>, &'static str> {
    validate_request(&caller, &request, "speech.wake.probe")?;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<crate::auth::DesktopIdentityState>().authenticated_person_id()?.ok_or("identity.authentication_required")?;
        #[cfg(windows)]
        app.state::<VoiceWakeState>().renderer.command_from_renderer();
        #[cfg(windows)]
        let result = if let Err(code) = app.state::<VoiceWakeState>().renderer.generation() {
            WakeProbe { available: false, platform: "windows".into(), languages: vec![], code: Some(code.into()) }
        } else {
            serde_json::from_value(windows::run_host(serde_json::json!({"action": "probe"}))?).map_err(|_| "speech.wake_host_failed")?
        };
        #[cfg(not(windows))]
        let result = WakeProbe { available: false, platform: std::env::consts::OS.into(), languages: vec![], code: Some("speech.wake_platform_unsupported".into()) };
        reply(request, result)
    }).await.map_err(|_| "speech.wake_worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn speech_wake_start(app: AppHandle, caller: Webview, request: CommandEnvelope<WakeStartRequest>) -> Result<CommandResponseEnvelope<WakeSnapshot>, &'static str> {
    validate_request(&caller, &request, "speech.wake.start")?;
    validate_start(&request.payload)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<crate::auth::DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        crate::ensure_personal_beichen_available(&app.state::<crate::mode::DesktopModeState>())?;
        let beichen = app.state::<crate::beichen::DesktopBeichenState>();
        let roles = beichen.llm_role_status(&scope.native.owner_person_id, &request.trace).map_err(|_| "speech.stt_unavailable")?;
        if !stt_available(roles.roles.stt.enabled, &roles.roles.stt.availability) { return Err("speech.stt_unavailable"); }
        identity.check_interconnect_scope(&scope)?;
        let state = app.state::<VoiceWakeState>();
        let event_app = app.clone();
        let snapshot = state.start(&scope.native.owner_person_id, &scope.epoch, &request.payload, move |snapshot| {
            let _ = event_app.emit_to("main", "yichen://voice-wake-closed", snapshot);
        })?;
        if identity.check_interconnect_scope(&scope).is_err() { state.stop_all()?; return Err("speech.wake_identity_changed"); }
        reply(request, snapshot)
    }).await.map_err(|_| "speech.wake_worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn speech_wake_poll(app: AppHandle, caller: Webview, request: CommandEnvelope<WakeSessionRequest>) -> Result<CommandResponseEnvelope<WakeSnapshot>, &'static str> {
    session_command(app, caller, request, false).await
}
#[tauri::command]
pub(crate) async fn speech_wake_stop(app: AppHandle, caller: Webview, request: CommandEnvelope<WakeSessionRequest>) -> Result<CommandResponseEnvelope<WakeSnapshot>, &'static str> {
    session_command(app, caller, request, true).await
}

async fn session_command(app: AppHandle, caller: Webview, request: CommandEnvelope<WakeSessionRequest>, stop: bool) -> Result<CommandResponseEnvelope<WakeSnapshot>, &'static str> {
    validate_request(&caller, &request, if stop { "speech.wake.stop" } else { "speech.wake.poll" })?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<crate::auth::DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let snapshot = app.state::<VoiceWakeState>().session(&scope.native.owner_person_id, &scope.epoch, &request.payload.session_id, stop)?;
        identity.check_interconnect_scope(&scope)?;
        reply(request, snapshot)
    }).await.map_err(|_| "speech.wake_worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn speech_wake_cue_generate(app: AppHandle, caller: Webview, request: CommandEnvelope<WakeCueRequest>) -> Result<CommandResponseEnvelope<WakeCueAudio>, &'static str> {
    validate_request(&caller, &request, "speech.wake.cue_generate")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<crate::auth::DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let audio = app.state::<VoiceWakeState>().cue(&request.payload.cue)?;
        identity.check_interconnect_scope(&scope)?;
        reply(request, audio)
    }).await.map_err(|_| "speech.wake_worker_unavailable")?
}

fn stt_available(enabled: bool, availability: &str) -> bool { enabled && availability == "ready" }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wake_requires_explicit_enabled_and_bounded_language_keyword() {
        let request = |keyword: &str, enabled| WakeStartRequest { keyword: keyword.into(), enabled, language: "zh-CN".into() };
        assert_eq!(validate_start(&request("北辰", false)), Err("speech.wake_not_enabled"));
        assert_eq!(validate_start(&request("北辰", true)), Ok(()));
        for keyword in ["", "\n", "hello\0world"] { assert!(validate_start(&request(keyword, true)).is_err()); }
        assert!(validate_start(&request(&"词".repeat(65), true)).is_err());
        assert!(!valid_session_id("arbitrary")); assert!(valid_session_id(&format!("wake-{}", "a".repeat(32))));
    }
    #[test]
    fn wake_stt_readiness_does_not_accept_disabled_or_unavailable_routes() {
        assert!(stt_available(true, "ready"));
        assert!(!stt_available(false, "ready"));
        for status in ["disabled", "unconfigured", "unavailable", "healthy", ""] { assert!(!stt_available(true, status)); }
    }
    #[test]
    fn native_renderer_lifetime_has_no_visibility_or_javascript_timer_lease() {
        let renderer = RendererLifetime::default();
        assert_eq!(renderer.generation(), Err("speech.wake_lifecycle_unavailable"));
        renderer.installed();
        let old = renderer.generation().unwrap();
        for _ in 0..10_000 { assert!(renderer.owns(old)); }
        renderer.invalidate();
        assert!(!renderer.owns(old));
        renderer.available.store(true, Ordering::Release);
        assert!(!renderer.owns(old));
        assert!(renderer.owns(renderer.generation().unwrap()));
        renderer.invalidate();
        renderer.recoverable.store(true, Ordering::Release);
        renderer.command_from_renderer();
        assert!(renderer.generation().is_ok());
        renderer.invalidate();
        renderer.command_from_renderer();
        assert!(renderer.generation().is_err());
    }
}
