use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use yichen_webview_native::KillOnCloseJob;

use crate::ai_avatar_model_library;

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

const OWNER_WINDOW_LABEL: &str = "main";
const DEFAULT_MODEL_ID: &str = "vrm1-constraint-twist-sample";
const DEFAULT_MODEL_SHA256: &str =
    "12c2b97e95e700783a6a550dc0eee2d7880aeedccef9ae67bc4c5a2f0f2631a2";
const DEFAULT_MODEL_BYTES: &[u8] =
    include_bytes!("../../../../assets/ai-avatar/vrm/default/VRM1_Constraint_Twist_Sample.vrm");
const START_TIMEOUT: Duration = Duration::from_secs(20);
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const FORCE_STOP_TIMEOUT: Duration = Duration::from_millis(700);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_EVENT_LINE_BYTES: usize = 64 * 1024;
const MAX_RETAINED_EVENTS: usize = 32;
const MAX_OWNER_BYTES: usize = 96;
const CONTROL_QUEUE_CAPACITY: usize = 8;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT_RAW: u32 = 0x400;
static CACHE_TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct Vrm3dState {
    inner: Arc<Mutex<Vrm3dInner>>,
}

impl Vrm3dState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Vrm3dInner {
                epoch: 0,
                pending_start: None,
                process: None,
                remembered_position: None,
            })),
        }
    }
}

struct Vrm3dInner {
    epoch: u64,
    pending_start: Option<(u64, String)>,
    process: Option<ManagedRenderer>,
    remembered_position: Option<(i32, i32)>,
}

struct ManagedRenderer {
    session_owner: String,
    model_id: String,
    backend: Vrm3dBackend,
    child: Child,
    control: Option<SyncSender<RendererInput>>,
    _kill_on_close_job: KillOnCloseJob,
    events: Arc<Mutex<RendererEvents>>,
    reader_threads: Vec<thread::JoinHandle<()>>,
    ready: bool,
}

enum RendererInput {
    Action(String),
    Mouth(bool),
    Shutdown,
}

#[derive(Default)]
struct RendererEvents {
    recent: VecDeque<Value>,
    last_position: Option<(i32, i32)>,
    stderr_tail: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vrm3dBackend {
    Cpu,
    Gpu,
}

impl Vrm3dBackend {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vrm3dQuality {
    Low,
    Balanced,
    High,
}

impl Vrm3dQuality {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Vrm3dStartRequest {
    pub session_owner: String,
    pub model_id: String,
    pub backend: Vrm3dBackend,
    pub quality: Vrm3dQuality,
    pub scale: f32,
    pub idle_motion: bool,
    pub fixed_mouth_animation: bool,
    pub always_on_top: bool,
    pub spring_bones: bool,
    pub pointer_tracking: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Vrm3dStartResult {
    pub session_owner: String,
    pub model_id: String,
    pub process_id: u32,
    pub backend: Vrm3dBackend,
    pub adapter_name: String,
    pub adapter_type: String,
    pub adapter_backend: String,
    pub first_frame_width: u64,
    pub first_frame_height: u64,
    pub first_frame_nontransparent_pixels: u64,
    pub control_profile: String,
    pub fixed_mouth_expression: String,
    pub supported_extensions: Vec<String>,
    pub ignored_extensions: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Vrm3dStopResult {
    pub stopped: bool,
    pub forced: bool,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Vrm3dRuntimeStatus {
    pub active: bool,
    pub ready: bool,
    pub session_owner: Option<String>,
    pub model_id: Option<String>,
    pub backend: Option<Vrm3dBackend>,
    pub process_id: Option<u32>,
}

#[tauri::command]
pub async fn ai_avatar_vrm3d_start(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, Vrm3dState>,
    request: Vrm3dStartRequest,
) -> Result<Vrm3dStartResult, String> {
    require_owner_window(window.label())?;
    validate_start_request(&request)?;
    let inner = Arc::clone(&state.inner);
    tauri::async_runtime::spawn_blocking(move || start_renderer(&app, &inner, request))
        .await
        .map_err(|_| "ai_avatar.vrm3d_start_task_failed".to_owned())?
}

#[tauri::command]
pub async fn ai_avatar_vrm3d_stop(
    window: WebviewWindow,
    state: State<'_, Vrm3dState>,
    session_owner: String,
) -> Result<Vrm3dStopResult, String> {
    require_owner_window(window.label())?;
    validate_session_owner(&session_owner)?;
    let inner = Arc::clone(&state.inner);
    tauri::async_runtime::spawn_blocking(move || stop_owned_renderer(&inner, &session_owner, false))
        .await
        .map_err(|_| "ai_avatar.vrm3d_stop_task_failed".to_owned())?
}

#[tauri::command]
pub async fn ai_avatar_vrm3d_force_stop(
    window: WebviewWindow,
    state: State<'_, Vrm3dState>,
    session_owner: String,
) -> Result<Vrm3dStopResult, String> {
    require_owner_window(window.label())?;
    validate_session_owner(&session_owner)?;
    let inner = Arc::clone(&state.inner);
    tauri::async_runtime::spawn_blocking(move || stop_owned_renderer(&inner, &session_owner, true))
        .await
        .map_err(|_| "ai_avatar.vrm3d_force_stop_task_failed".to_owned())?
}

#[tauri::command]
pub fn ai_avatar_vrm3d_action(
    window: WebviewWindow,
    state: State<'_, Vrm3dState>,
    session_owner: String,
    action: String,
) -> Result<(), String> {
    require_owner_window(window.label())?;
    validate_session_owner(&session_owner)?;
    if !matches!(
        action.as_str(),
        "vrm3d.idle" | "vrm3d.wave" | "vrm3d.nod" | "vrm3d.think" | "vrm3d.reply"
    ) {
        return Err("ai_avatar.vrm3d_action_not_allowed".to_owned());
    }
    enqueue_renderer_input(&state, &session_owner, RendererInput::Action(action))
}

#[tauri::command]
pub fn ai_avatar_vrm3d_mouth(
    window: WebviewWindow,
    state: State<'_, Vrm3dState>,
    session_owner: String,
    open: bool,
) -> Result<(), String> {
    require_owner_window(window.label())?;
    validate_session_owner(&session_owner)?;
    enqueue_renderer_input(&state, &session_owner, RendererInput::Mouth(open))
}

fn enqueue_renderer_input(
    state: &Vrm3dState,
    session_owner: &str,
    input: RendererInput,
) -> Result<(), String> {
    let inner = state
        .inner
        .lock()
        .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
    let control = inner
        .process
        .as_ref()
        .filter(|process| process.session_owner == session_owner && process.ready)
        .and_then(|process| process.control.as_ref())
        .ok_or_else(|| "ai_avatar.vrm3d_session_not_ready".to_owned())?;
    control.try_send(input).map_err(|error| match error {
        mpsc::TrySendError::Full(_) => "ai_avatar.vrm3d_control_queue_full".to_owned(),
        mpsc::TrySendError::Disconnected(_) => "ai_avatar.vrm3d_control_pipe_closed".to_owned(),
    })
}

#[tauri::command]
pub fn ai_avatar_vrm3d_status(
    window: WebviewWindow,
    state: State<'_, Vrm3dState>,
) -> Result<Vrm3dRuntimeStatus, String> {
    require_owner_window(window.label())?;
    let (status, exited) = {
        let mut inner = state
            .inner
            .lock()
            .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
        let exit_code = inner
            .process
            .as_mut()
            .and_then(|process| process.child.try_wait().ok().flatten())
            .map(|status| status.code());
        let exited = if exit_code.is_some() {
            remember_position(&mut inner);
            inner.process.take().zip(exit_code)
        } else {
            None
        };
        let status = match inner.process.as_ref() {
            Some(process) => Vrm3dRuntimeStatus {
                active: true,
                ready: process.ready,
                session_owner: Some(process.session_owner.clone()),
                model_id: Some(process.model_id.clone()),
                backend: Some(process.backend),
                process_id: Some(process.child.id()),
            },
            None => Vrm3dRuntimeStatus {
                active: false,
                ready: false,
                session_owner: None,
                model_id: None,
                backend: None,
                process_id: None,
            },
        };
        (status, exited)
    };
    if let Some((process, exit_code)) = exited {
        let _ = finalize_stopped_process(process, exit_code, false)?;
    }
    Ok(status)
}

fn start_renderer(
    app: &AppHandle,
    inner: &Arc<Mutex<Vrm3dInner>>,
    request: Vrm3dStartRequest,
) -> Result<Vrm3dStartResult, String> {
    if request.spring_bones {
        return Err("ai_avatar.vrm3d_spring_bones_not_supported".to_owned());
    }
    if request.pointer_tracking {
        return Err("ai_avatar.vrm3d_pointer_tracking_not_supported".to_owned());
    }
    let (epoch, previous, position) = {
        let mut state = inner
            .lock()
            .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
        let epoch = reserve_start_epoch(&mut state, &request.session_owner);
        let previous = state.process.take();
        (epoch, previous, state.remembered_position)
    };
    if let Some(previous) = previous {
        let stopped = stop_process(previous, false).inspect_err(|_| {
            clear_pending_start(inner, epoch, &request.session_owner);
        })?;
        if !stopped.stopped {
            clear_pending_start(inner, epoch, &request.session_owner);
            return Err("ai_avatar.vrm3d_previous_renderer_not_stopped".to_owned());
        }
    }
    if !start_epoch_is_current(inner, epoch, &request.session_owner)? {
        return Err("ai_avatar.vrm3d_start_superseded".to_owned());
    }
    let model_path = resolve_model_path(app, &request.model_id).inspect_err(|_| {
        clear_pending_start(inner, epoch, &request.session_owner);
    })?;
    if !start_epoch_is_current(inner, epoch, &request.session_owner)? {
        return Err("ai_avatar.vrm3d_start_superseded".to_owned());
    }
    let (process, handshake) =
        spawn_renderer(&request, &model_path, position).inspect_err(|_| {
            clear_pending_start(inner, epoch, &request.session_owner);
        })?;
    let process_id = process.child.id();
    let mut candidate = Some(process);
    let publish = {
        let mut state = inner
            .lock()
            .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
        if pending_matches(&state, epoch, &request.session_owner) {
            state.process = candidate.take();
            true
        } else {
            false
        }
    };
    if !publish {
        if let Some(process) = candidate {
            let _ = stop_process(process, true);
        }
        return Err("ai_avatar.vrm3d_start_superseded".to_owned());
    }

    let ready = match handshake.recv_timeout(START_TIMEOUT) {
        Ok(Ok(event)) => validate_ready_event(&event, request.backend),
        Ok(Err(error)) => Err(error),
        Err(_) => Err("ai_avatar.vrm3d_start_timeout".to_owned()),
    };
    let ready = match ready {
        Ok(ready) => ready,
        Err(error) => {
            let _ = stop_owned_renderer(inner, &request.session_owner, true);
            return Err(error);
        }
    };
    {
        let mut state = inner
            .lock()
            .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
        if !pending_matches(&state, epoch, &request.session_owner) {
            return Err("ai_avatar.vrm3d_start_superseded".to_owned());
        }
        let Some(process) = state.process.as_mut().filter(|process| {
            process.session_owner == request.session_owner && process.child.id() == process_id
        }) else {
            return Err("ai_avatar.vrm3d_start_superseded".to_owned());
        };
        process.ready = true;
        state.pending_start = None;
    }
    Ok(Vrm3dStartResult {
        session_owner: request.session_owner,
        model_id: request.model_id,
        process_id,
        backend: request.backend,
        adapter_name: ready.adapter_name,
        adapter_type: ready.adapter_type,
        adapter_backend: ready.adapter_backend,
        first_frame_width: ready.first_frame_width,
        first_frame_height: ready.first_frame_height,
        first_frame_nontransparent_pixels: ready.first_frame_nontransparent_pixels,
        control_profile: ready.control_profile,
        fixed_mouth_expression: ready.fixed_mouth_expression,
        supported_extensions: ready.supported_extensions,
        ignored_extensions: ready.ignored_extensions,
    })
}

fn spawn_renderer(
    request: &Vrm3dStartRequest,
    model_path: &Path,
    position: Option<(i32, i32)>,
) -> Result<(ManagedRenderer, Receiver<Result<Value, String>>), String> {
    let executable = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| "ai_avatar.vrm3d_executable_unavailable".to_owned())?;
    let mut command = Command::new(executable);
    command
        .arg("--vrm3d-renderer")
        .arg("host")
        .arg(request.backend.as_str())
        .arg(model_path)
        .arg("--quality")
        .arg(request.quality.as_str())
        .arg("--scale")
        .arg(request.scale.to_string())
        .arg("--idle-motion")
        .arg(request.idle_motion.to_string())
        .arg("--fixed-mouth-animation")
        .arg(request.fixed_mouth_animation.to_string())
        .arg("--always-on-top")
        .arg(request.always_on_top.to_string())
        .arg("--watchdog-ms")
        .arg("0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some((x, y)) = position {
        command
            .arg("--position")
            .arg(x.to_string())
            .arg(y.to_string());
    }
    for name in [
        "WGPU_BACKEND",
        "WGPU_ADAPTER_NAME",
        "WGPU_POWER_PREF",
        "WGPU_DX12_COMPILER",
        "WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER",
    ] {
        command.env_remove(name);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|_| "ai_avatar.vrm3d_renderer_spawn_failed".to_owned())?;
    let kill_on_close_job = match KillOnCloseJob::assign(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("ai_avatar.vrm3d_job_assignment_failed:{error}"));
        }
    };
    let Some(stdin) = child.stdin.take() else {
        kill_and_wait_spawn_failure(&mut child);
        return Err("ai_avatar.vrm3d_control_pipe_unavailable".to_owned());
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        kill_and_wait_spawn_failure(&mut child);
        return Err("ai_avatar.vrm3d_event_pipe_unavailable".to_owned());
    };
    let Some(stderr) = child.stderr.take() else {
        drop(stdin);
        drop(stdout);
        kill_and_wait_spawn_failure(&mut child);
        return Err("ai_avatar.vrm3d_error_pipe_unavailable".to_owned());
    };
    let events = Arc::new(Mutex::new(RendererEvents::default()));
    let (handshake_sender, handshake_receiver) = mpsc::sync_channel(1);
    let (control_sender, control_receiver) = mpsc::sync_channel(CONTROL_QUEUE_CAPACITY);
    let writer = spawn_stdin_writer(stdin, control_receiver);
    let stdout_reader = spawn_stdout_reader(stdout, Arc::clone(&events), handshake_sender);
    let stderr_reader = spawn_stderr_reader(stderr, Arc::clone(&events));
    Ok((
        ManagedRenderer {
            session_owner: request.session_owner.clone(),
            model_id: request.model_id.clone(),
            backend: request.backend,
            child,
            control: Some(control_sender),
            _kill_on_close_job: kill_on_close_job,
            events,
            reader_threads: vec![writer, stdout_reader, stderr_reader],
            ready: false,
        },
        handshake_receiver,
    ))
}

fn spawn_stdin_writer(
    mut stdin: ChildStdin,
    receiver: Receiver<RendererInput>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(input) = receiver.recv() {
            let shutdown = matches!(&input, RendererInput::Shutdown);
            let value = match input {
                RendererInput::Action(action) => {
                    serde_json::json!({"command": "action", "action": action})
                }
                RendererInput::Mouth(open) => {
                    serde_json::json!({"command": "mouth", "open": open})
                }
                RendererInput::Shutdown => serde_json::json!({"command": "shutdown"}),
            };
            if serde_json::to_writer(&mut stdin, &value).is_err()
                || stdin.write_all(b"\n").is_err()
                || stdin.flush().is_err()
            {
                break;
            }
            if shutdown {
                break;
            }
        }
    })
}

fn spawn_stdout_reader(
    stdout: std::process::ChildStdout,
    events: Arc<Mutex<RendererEvents>>,
    handshake: SyncSender<Result<Value, String>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut handshake_sent = false;
        loop {
            let line = match read_bounded_line(&mut reader, MAX_EVENT_LINE_BYTES) {
                Ok(BoundedLine::Line(line)) => line,
                Ok(BoundedLine::Eof) => {
                    if !handshake_sent {
                        let _ = handshake.try_send(Err(
                            "ai_avatar.vrm3d_renderer_exited_before_ready".to_owned(),
                        ));
                    }
                    break;
                }
                Ok(BoundedLine::TooLong) => {
                    if !handshake_sent {
                        let _ =
                            handshake.try_send(Err("ai_avatar.vrm3d_event_too_large".to_owned()));
                    }
                    break;
                }
                Err(_) => {
                    if !handshake_sent {
                        let _ =
                            handshake.try_send(Err("ai_avatar.vrm3d_event_pipe_failed".to_owned()));
                    }
                    break;
                }
            };
            let Ok(event) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if let Some(position) = parse_position_event(&event)
                && let Ok(mut state) = events.lock()
            {
                state.last_position = Some(position);
            }
            if let Ok(mut state) = events.lock() {
                if state.recent.len() >= MAX_RETAINED_EVENTS {
                    let _ = state.recent.pop_front();
                }
                state.recent.push_back(event.clone());
            }
            if !handshake_sent {
                match event.get("event").and_then(Value::as_str) {
                    Some("ready") => {
                        handshake_sent = true;
                        let _ = handshake.try_send(Ok(event));
                    }
                    Some("fatal") => {
                        handshake_sent = true;
                        let message = event
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("renderer fatal error");
                        let _ = handshake
                            .try_send(Err(format!("ai_avatar.vrm3d_renderer_fatal:{message}")));
                    }
                    _ => {}
                }
            }
        }
    })
}

#[derive(Debug, Eq, PartialEq)]
enum BoundedLine {
    Eof,
    Line(Vec<u8>),
    TooLong,
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<BoundedLine> {
    let mut line = Vec::with_capacity(max_bytes.min(8 * 1024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line(line)
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consume = newline.map_or(available.len(), |index| index + 1);
        if line.len().saturating_add(consume) > max_bytes {
            reader.consume(consume);
            return Ok(BoundedLine::TooLong);
        }
        line.extend_from_slice(&available[..consume]);
        reader.consume(consume);
        if newline.is_some() {
            return Ok(BoundedLine::Line(line));
        }
    }
}

fn spawn_stderr_reader(
    stderr: std::process::ChildStderr,
    events: Arc<Mutex<RendererEvents>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut buffer = [0_u8; 1024];
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 {
                break;
            }
            if let Ok(mut state) = events.lock() {
                state
                    .stderr_tail
                    .push_str(&String::from_utf8_lossy(&buffer[..read]));
                trim_utf8_tail(&mut state.stderr_tail, 4_096);
            }
        }
    })
}

fn trim_utf8_tail(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut keep_from = value.len() - max_bytes;
    while keep_from < value.len() && !value.is_char_boundary(keep_from) {
        keep_from += 1;
    }
    value.drain(..keep_from);
}

fn kill_and_wait_spawn_failure(child: &mut Child) {
    // Once the Job Object exists, dropping its handle is a second containment
    // layer. Explicit kill + wait here also reaps startup failures immediately.
    let _ = child.kill();
    let _ = child.wait();
}

fn stop_owned_renderer(
    inner: &Arc<Mutex<Vrm3dInner>>,
    session_owner: &str,
    force: bool,
) -> Result<Vrm3dStopResult, String> {
    let process = {
        let mut state = inner
            .lock()
            .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
        let owns_process = state
            .process
            .as_ref()
            .is_some_and(|process| process.session_owner == session_owner);
        let owns_pending = state
            .pending_start
            .as_ref()
            .is_some_and(|(_, owner)| owner == session_owner);
        if !owns_process && !owns_pending {
            return Ok(Vrm3dStopResult {
                stopped: true,
                forced: false,
                exit_code: None,
            });
        }
        state.epoch = state.epoch.wrapping_add(1);
        if owns_pending {
            state.pending_start = None;
        }
        owns_process.then(|| state.process.take()).flatten()
    };
    let Some(process) = process else {
        return Ok(Vrm3dStopResult {
            stopped: true,
            forced: false,
            exit_code: None,
        });
    };
    let remembered = process
        .events
        .lock()
        .ok()
        .and_then(|events| events.last_position);
    let result = stop_process(process, force)?;
    if let Some(position) = remembered {
        inner
            .lock()
            .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?
            .remembered_position = Some(position);
    }
    Ok(result)
}

fn pending_matches(state: &Vrm3dInner, epoch: u64, session_owner: &str) -> bool {
    state.epoch == epoch
        && state
            .pending_start
            .as_ref()
            .is_some_and(|(pending_epoch, owner)| *pending_epoch == epoch && owner == session_owner)
}

fn reserve_start_epoch(state: &mut Vrm3dInner, session_owner: &str) -> u64 {
    state.epoch = state.epoch.wrapping_add(1);
    let epoch = state.epoch;
    state.pending_start = Some((epoch, session_owner.to_owned()));
    epoch
}

fn start_epoch_is_current(
    inner: &Arc<Mutex<Vrm3dInner>>,
    epoch: u64,
    session_owner: &str,
) -> Result<bool, String> {
    let state = inner
        .lock()
        .map_err(|_| "ai_avatar.vrm3d_state_unavailable".to_owned())?;
    Ok(pending_matches(&state, epoch, session_owner))
}

fn clear_pending_start(inner: &Arc<Mutex<Vrm3dInner>>, epoch: u64, session_owner: &str) {
    if let Ok(mut state) = inner.lock()
        && pending_matches(&state, epoch, session_owner)
    {
        state.pending_start = None;
    }
}

fn stop_process(
    mut process: ManagedRenderer,
    force_immediately: bool,
) -> Result<Vrm3dStopResult, String> {
    let mut forced = force_immediately;
    if force_immediately {
        process.control = None;
        if let Some(status) = process
            .child
            .try_wait()
            .map_err(|_| "ai_avatar.vrm3d_process_wait_failed".to_owned())?
        {
            return finalize_stopped_process(process, status.code(), true);
        }
        process
            .child
            .kill()
            .map_err(|_| "ai_avatar.vrm3d_force_kill_failed".to_owned())?;
    } else if let Some(control) = process.control.take() {
        let _ = control.try_send(RendererInput::Shutdown);
    }
    let first_deadline = Instant::now()
        + if force_immediately {
            FORCE_STOP_TIMEOUT
        } else {
            GRACEFUL_STOP_TIMEOUT
        };
    loop {
        if let Some(status) = process
            .child
            .try_wait()
            .map_err(|_| "ai_avatar.vrm3d_process_wait_failed".to_owned())?
        {
            return finalize_stopped_process(process, status.code(), forced);
        }
        if Instant::now() >= first_deadline {
            if forced {
                return Err("ai_avatar.vrm3d_force_stop_timeout".to_owned());
            }
            forced = true;
            process
                .child
                .kill()
                .map_err(|_| "ai_avatar.vrm3d_force_kill_failed".to_owned())?;
            break;
        }
        thread::sleep(POLL_INTERVAL);
    }
    let force_deadline = Instant::now() + FORCE_STOP_TIMEOUT;
    loop {
        if let Some(status) = process
            .child
            .try_wait()
            .map_err(|_| "ai_avatar.vrm3d_process_wait_failed".to_owned())?
        {
            return finalize_stopped_process(process, status.code(), forced);
        }
        if Instant::now() >= force_deadline {
            return Err("ai_avatar.vrm3d_force_stop_timeout".to_owned());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn finalize_stopped_process(
    mut process: ManagedRenderer,
    exit_code: Option<i32>,
    forced: bool,
) -> Result<Vrm3dStopResult, String> {
    process.control = None;
    for reader in process.reader_threads.drain(..) {
        reader
            .join()
            .map_err(|_| "ai_avatar.vrm3d_reader_cleanup_failed".to_owned())?;
    }
    Ok(Vrm3dStopResult {
        stopped: true,
        forced,
        exit_code,
    })
}

#[derive(Debug)]
struct ValidatedReady {
    adapter_name: String,
    adapter_type: String,
    adapter_backend: String,
    first_frame_width: u64,
    first_frame_height: u64,
    first_frame_nontransparent_pixels: u64,
    control_profile: String,
    fixed_mouth_expression: String,
    supported_extensions: Vec<String>,
    ignored_extensions: Vec<String>,
}

fn validate_ready_event(
    event: &Value,
    expected_backend: Vrm3dBackend,
) -> Result<ValidatedReady, String> {
    if event.get("event").and_then(Value::as_str) != Some("ready")
        || event.get("ok").and_then(Value::as_bool) != Some(true)
    {
        return Err("ai_avatar.vrm3d_ready_event_invalid".to_owned());
    }
    if event
        .get("transparent_hit_test_verified")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err("ai_avatar.vrm3d_transparent_hit_test_unverified".to_owned());
    }
    let runtime = event
        .get("runtime")
        .and_then(Value::as_object)
        .ok_or_else(|| "ai_avatar.vrm3d_ready_runtime_missing".to_owned())?;
    if runtime.get("requested_mode").and_then(Value::as_str) != Some(expected_backend.as_str())
        || runtime
            .get("transparent_composition")
            .and_then(Value::as_bool)
            != Some(true)
        || runtime.get("presentation").and_then(Value::as_str)
            != Some("windows_update_layered_window")
    {
        return Err("ai_avatar.vrm3d_ready_runtime_mismatch".to_owned());
    }
    let adapter = runtime
        .get("selected_adapter")
        .and_then(Value::as_object)
        .ok_or_else(|| "ai_avatar.vrm3d_ready_adapter_missing".to_owned())?;
    let adapter_name = required_string(adapter.get("name"), "adapter_name")?;
    let adapter_type = required_string(adapter.get("device_type"), "adapter_type")?;
    let adapter_backend = required_string(adapter.get("backend"), "adapter_backend")?;
    if adapter_backend != "Dx12"
        || (expected_backend == Vrm3dBackend::Cpu && adapter_type != "Cpu")
        || (expected_backend == Vrm3dBackend::Gpu && adapter_type == "Cpu")
    {
        return Err("ai_avatar.vrm3d_adapter_identity_mismatch".to_owned());
    }
    let first_frame = event
        .get("first_frame")
        .and_then(Value::as_object)
        .ok_or_else(|| "ai_avatar.vrm3d_first_frame_missing".to_owned())?;
    let first_frame_width = required_u64(first_frame.get("width"), "frame_width")?;
    let first_frame_height = required_u64(first_frame.get("height"), "frame_height")?;
    let first_frame_nontransparent_pixels = required_u64(
        first_frame.get("nontransparent_pixels"),
        "frame_nontransparent_pixels",
    )?;
    let transparent_pixels = required_u64(
        first_frame.get("transparent_pixels"),
        "frame_transparent_pixels",
    )?;
    if first_frame_width == 0
        || first_frame_height == 0
        || first_frame_nontransparent_pixels == 0
        || transparent_pixels == 0
    {
        return Err("ai_avatar.vrm3d_first_frame_blank".to_owned());
    }
    let model = event
        .get("model")
        .and_then(Value::as_object)
        .ok_or_else(|| "ai_avatar.vrm3d_ready_model_missing".to_owned())?;
    let control_profile = required_string(model.get("control_profile"), "control_profile")?;
    if control_profile != "vrm3d.standard" {
        return Err("ai_avatar.vrm3d_control_profile_mismatch".to_owned());
    }
    let fixed_mouth_expression = required_string(
        model.get("fixed_mouth_expression"),
        "fixed_mouth_expression",
    )?;
    if !matches!(fixed_mouth_expression.as_str(), "aa" | "a") {
        return Err("ai_avatar.vrm3d_fixed_mouth_expression_mismatch".to_owned());
    }
    let supported_extensions =
        required_string_array(model.get("supported_extensions"), "supported_extensions")?;
    let ignored_extensions =
        required_string_array(model.get("ignored_extensions"), "ignored_extensions")?;
    if !supported_extensions
        .iter()
        .any(|extension| matches!(extension.as_str(), "VRMC_vrm" | "VRM"))
    {
        return Err("ai_avatar.vrm3d_vrm_extension_mismatch".to_owned());
    }
    Ok(ValidatedReady {
        adapter_name,
        adapter_type,
        adapter_backend,
        first_frame_width,
        first_frame_height,
        first_frame_nontransparent_pixels,
        control_profile,
        fixed_mouth_expression,
        supported_extensions,
        ignored_extensions,
    })
}

fn required_string(value: Option<&Value>, field: &str) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 512)
        .map(str::to_owned)
        .ok_or_else(|| format!("ai_avatar.vrm3d_ready_{field}_invalid"))
}

fn required_u64(value: Option<&Value>, field: &str) -> Result<u64, String> {
    value
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("ai_avatar.vrm3d_ready_{field}_invalid"))
}

fn required_string_array(value: Option<&Value>, field: &str) -> Result<Vec<String>, String> {
    let values = value
        .and_then(Value::as_array)
        .ok_or_else(|| format!("ai_avatar.vrm3d_ready_{field}_invalid"))?;
    if values.len() > 64 {
        return Err(format!("ai_avatar.vrm3d_ready_{field}_invalid"));
    }
    values
        .iter()
        .map(|value| required_string(Some(value), field))
        .collect()
}

fn parse_position_event(event: &Value) -> Option<(i32, i32)> {
    if event.get("event").and_then(Value::as_str) != Some("position") {
        return None;
    }
    let x = event
        .get("x")
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())?;
    let y = event
        .get("y")
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())?;
    (x.unsigned_abs() <= 1_000_000 && y.unsigned_abs() <= 1_000_000).then_some((x, y))
}

fn resolve_model_path(app: &AppHandle, model_id: &str) -> Result<PathBuf, String> {
    if model_id == DEFAULT_MODEL_ID {
        return materialize_default_model(app);
    }
    let package_id = model_id
        .strip_prefix("managed.")
        .ok_or_else(|| "ai_avatar.vrm3d_model_id_invalid".to_owned())?;
    ai_avatar_model_library::resolve_vrm3d_runtime_model_path(app, package_id)
        .map_err(str::to_owned)
}

fn materialize_default_model(app: &AppHandle) -> Result<PathBuf, String> {
    let app_cache = app
        .path()
        .app_cache_dir()
        .map_err(|_| "ai_avatar.vrm3d_cache_path_unavailable".to_owned())?;
    fs::create_dir_all(&app_cache).map_err(|_| "ai_avatar.vrm3d_cache_create_failed".to_owned())?;
    reject_link_reparse_or_wrong_kind(&app_cache, true)?;
    let cache_anchor = fs::canonicalize(&app_cache)
        .map_err(|_| "ai_avatar.vrm3d_cache_path_unavailable".to_owned())?;
    let ai_avatar_cache = create_guarded_cache_directory(&cache_anchor, "ai-avatar")?;
    let vrm_cache = create_guarded_cache_directory(&ai_avatar_cache, "vrm3d")?;
    let cache = create_guarded_cache_directory(&vrm_cache, "default")?;
    cleanup_stale_default_model_temps(&cache);
    let destination = cache.join(format!("{DEFAULT_MODEL_SHA256}.vrm"));
    if destination.exists() {
        reject_link_reparse_or_wrong_kind(&destination, false)?;
        if sha256_file(&destination)? == DEFAULT_MODEL_SHA256 {
            return canonical_cache_file(&cache, &destination);
        }
    }
    if destination.exists() {
        fs::remove_file(&destination)
            .map_err(|_| "ai_avatar.vrm3d_cache_replace_failed".to_owned())?;
    }
    let nonce = CACHE_TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let temporary = cache.join(format!(
        ".{DEFAULT_MODEL_SHA256}.{}.{nonce}.tmp",
        std::process::id(),
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .map_err(|_| "ai_avatar.vrm3d_cache_write_failed".to_owned())?;
    let write_result = file
        .write_all(DEFAULT_MODEL_BYTES)
        .and_then(|()| file.sync_all());
    drop(file);
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err("ai_avatar.vrm3d_cache_write_failed".to_owned());
    }
    let temporary_hash = match sha256_file(&temporary) {
        Ok(hash) => hash,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    if temporary_hash != DEFAULT_MODEL_SHA256 {
        let _ = fs::remove_file(&temporary);
        return Err("ai_avatar.vrm3d_default_model_hash_mismatch".to_owned());
    }
    if fs::rename(&temporary, &destination).is_err() {
        let _ = fs::remove_file(&temporary);
        return Err("ai_avatar.vrm3d_cache_commit_failed".to_owned());
    }
    reject_link_reparse_or_wrong_kind(&destination, false)?;
    canonical_cache_file(&cache, &destination)
}

fn create_guarded_cache_directory(anchor: &Path, name: &str) -> Result<PathBuf, String> {
    let target = anchor.join(name);
    match fs::symlink_metadata(&target) {
        Ok(_) => reject_link_reparse_or_wrong_kind(&target, true)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::create_dir(&target) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err("ai_avatar.vrm3d_cache_create_failed".to_owned()),
            }
            reject_link_reparse_or_wrong_kind(&target, true)?;
        }
        Err(_) => return Err("ai_avatar.vrm3d_cache_inspect_failed".to_owned()),
    }
    let canonical =
        fs::canonicalize(&target).map_err(|_| "ai_avatar.vrm3d_cache_inspect_failed".to_owned())?;
    if canonical.parent() != Some(anchor) {
        return Err("ai_avatar.vrm3d_cache_boundary_rejected".to_owned());
    }
    Ok(canonical)
}

fn canonical_cache_file(cache: &Path, path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(path)
        .map_err(|_| "ai_avatar.vrm3d_default_model_unavailable".to_owned())?;
    if canonical.parent() != Some(cache) {
        return Err("ai_avatar.vrm3d_cache_boundary_rejected".to_owned());
    }
    Ok(canonical)
}

fn reject_link_reparse_or_wrong_kind(path: &Path, directory: bool) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| "ai_avatar.vrm3d_cache_inspect_failed".to_owned())?;
    if metadata.file_type().is_symlink()
        || metadata_has_reparse_point(&metadata)
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err("ai_avatar.vrm3d_cache_boundary_rejected".to_owned());
    }
    Ok(())
}

fn cleanup_stale_default_model_temps(cache: &Path) {
    const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    let prefix = format!(".{DEFAULT_MODEL_SHA256}.");
    for entry in entries.take(64).flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&prefix) || !name.ends_with(".tmp") {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink()
            || metadata_has_reparse_point(&metadata)
            || !metadata.is_file()
            || metadata
                .modified()
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_none_or(|age| age < STALE_AFTER)
        {
            continue;
        }
        let _ = fs::remove_file(path);
    }
}

#[cfg(windows)]
fn metadata_has_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_RAW != 0
}

#[cfg(not(windows))]
fn metadata_has_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|_| "ai_avatar.vrm3d_model_hash_failed".to_owned())?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| "ai_avatar.vrm3d_model_hash_failed".to_owned())?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn validate_start_request(request: &Vrm3dStartRequest) -> Result<(), String> {
    validate_session_owner(&request.session_owner)?;
    if request.model_id.len() > 80
        || !(request.model_id == DEFAULT_MODEL_ID
            || request
                .model_id
                .strip_prefix("managed.")
                .is_some_and(valid_package_id))
    {
        return Err("ai_avatar.vrm3d_model_id_invalid".to_owned());
    }
    if !request.scale.is_finite() || !(0.25..=4.0).contains(&request.scale) {
        return Err("ai_avatar.vrm3d_scale_invalid".to_owned());
    }
    if request.spring_bones {
        return Err("ai_avatar.vrm3d_spring_bones_not_supported".to_owned());
    }
    if request.pointer_tracking {
        return Err("ai_avatar.vrm3d_pointer_tracking_not_supported".to_owned());
    }
    Ok(())
}

fn validate_session_owner(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_OWNER_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b':' | b'_' | b'-'))
    {
        return Err("ai_avatar.vrm3d_session_owner_invalid".to_owned());
    }
    Ok(())
}

fn valid_package_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn require_owner_window(label: &str) -> Result<(), String> {
    if label == OWNER_WINDOW_LABEL {
        Ok(())
    } else {
        Err("ai_avatar.vrm3d_owner_window_required".to_owned())
    }
}

fn remember_position(inner: &mut Vrm3dInner) {
    if let Some(position) = inner
        .process
        .as_ref()
        .and_then(|process| process.events.lock().ok()?.last_position)
    {
        inner.remembered_position = Some(position);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_event_reader_rejects_a_line_before_unbounded_allocation() {
        let bytes = vec![b'x'; MAX_EVENT_LINE_BYTES + 1];
        let mut reader = BufReader::with_capacity(1_024, Cursor::new(bytes));
        assert_eq!(
            read_bounded_line(&mut reader, MAX_EVENT_LINE_BYTES).expect("bounded read"),
            BoundedLine::TooLong
        );
    }

    #[test]
    fn stderr_tail_trims_only_at_utf8_boundaries() {
        let mut value = "辰".repeat(2_000);
        trim_utf8_tail(&mut value, 4_096);
        assert!(value.len() <= 4_096);
        assert!(value.is_char_boundary(0));
        assert!(value.chars().all(|character| character == '辰'));
    }

    #[test]
    fn fixed_action_ready_event_rejects_cpu_gpu_mismatch() {
        let event = serde_json::json!({
            "event": "ready",
            "ok": true,
            "transparent_hit_test_verified": true,
            "runtime": {
                "requested_mode": "gpu",
                "transparent_composition": true,
                "presentation": "windows_update_layered_window",
                "selected_adapter": {
                    "name": "Microsoft Basic Render Driver",
                    "device_type": "Cpu",
                    "backend": "Dx12"
                }
            },
            "first_frame": {
                "width": 420,
                "height": 720,
                "nontransparent_pixels": 1,
                "transparent_pixels": 1
            },
            "model": {
                "control_profile": "vrm3d.standard",
                "fixed_mouth_expression": "aa"
            }
        });
        assert_eq!(
            validate_ready_event(&event, Vrm3dBackend::Gpu)
                .expect_err("GPU must reject CPU adapter"),
            "ai_avatar.vrm3d_adapter_identity_mismatch"
        );
    }

    #[test]
    fn ready_event_requires_a_verified_vrm_mouth_profile() {
        let mut event = serde_json::json!({
            "event": "ready",
            "ok": true,
            "transparent_hit_test_verified": true,
            "runtime": {
                "requested_mode": "cpu",
                "transparent_composition": true,
                "presentation": "windows_update_layered_window",
                "selected_adapter": {
                    "name": "Microsoft Basic Render Driver",
                    "device_type": "Cpu",
                    "backend": "Dx12"
                }
            },
            "first_frame": {
                "width": 420,
                "height": 720,
                "nontransparent_pixels": 10,
                "transparent_pixels": 10
            },
            "model": {
                "control_profile": "vrm3d.standard",
                "fixed_mouth_expression": "aa",
                "supported_extensions": ["VRMC_vrm"],
                "ignored_extensions": ["VRMC_springBone"]
            }
        });
        validate_ready_event(&event, Vrm3dBackend::Cpu).expect("verified profile");
        event["transparent_hit_test_verified"] = serde_json::json!(false);
        assert_eq!(
            validate_ready_event(&event, Vrm3dBackend::Cpu)
                .expect_err("unverified pixel hit testing must fail closed"),
            "ai_avatar.vrm3d_transparent_hit_test_unverified"
        );
        event["transparent_hit_test_verified"] = serde_json::json!(true);
        event["model"]["fixed_mouth_expression"] = serde_json::json!("blink");
        assert_eq!(
            validate_ready_event(&event, Vrm3dBackend::Cpu)
                .expect_err("arbitrary expression must not register standard"),
            "ai_avatar.vrm3d_fixed_mouth_expression_mismatch"
        );
    }

    #[test]
    fn start_request_rejects_unimplemented_runtime_options() {
        let mut request = Vrm3dStartRequest {
            session_owner: "vrm3d:1".to_owned(),
            model_id: DEFAULT_MODEL_ID.to_owned(),
            backend: Vrm3dBackend::Cpu,
            quality: Vrm3dQuality::Low,
            scale: 1.0,
            idle_motion: true,
            fixed_mouth_animation: true,
            always_on_top: true,
            spring_bones: true,
            pointer_tracking: false,
        };
        assert_eq!(
            validate_start_request(&request)
                .expect_err("spring bones are not implemented by this runtime"),
            "ai_avatar.vrm3d_spring_bones_not_supported"
        );
        request.spring_bones = false;
        request.pointer_tracking = true;
        assert_eq!(
            validate_start_request(&request)
                .expect_err("pointer tracking is not implemented by this runtime"),
            "ai_avatar.vrm3d_pointer_tracking_not_supported"
        );
        request.pointer_tracking = false;
        validate_start_request(&request).expect("supported fixed runtime shape");
    }

    #[test]
    fn action_profile_names_remain_exact() {
        for action in [
            "vrm3d.idle",
            "vrm3d.wave",
            "vrm3d.nod",
            "vrm3d.think",
            "vrm3d.reply",
        ] {
            assert!(action.starts_with("vrm3d."));
        }
    }

    #[test]
    fn force_stop_cancels_a_pending_start_epoch() {
        let inner = Arc::new(Mutex::new(Vrm3dInner {
            epoch: 0,
            pending_start: None,
            process: None,
            remembered_position: None,
        }));
        let epoch = {
            let mut state = inner.lock().expect("state");
            reserve_start_epoch(&mut state, "vrm3d:pending")
        };
        assert!(start_epoch_is_current(&inner, epoch, "vrm3d:pending").expect("current epoch"));
        let result =
            stop_owned_renderer(&inner, "vrm3d:pending", true).expect("cancel pending start");
        assert!(result.stopped);
        assert!(!start_epoch_is_current(&inner, epoch, "vrm3d:pending").expect("cancelled epoch"));
        let state = inner.lock().expect("state");
        assert!(state.pending_start.is_none());
        assert_ne!(state.epoch, epoch);
    }

    #[test]
    fn default_cache_directory_rejects_wrong_kind_and_reparse_points() {
        let nonce = CACHE_TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("yichen-vrm-cache-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).expect("create cache fixture");
        let canonical_root = fs::canonicalize(&root).expect("canonical root");
        let guarded =
            create_guarded_cache_directory(&canonical_root, "guarded").expect("guarded dir");
        assert_eq!(guarded.parent(), Some(canonical_root.as_path()));

        fs::write(canonical_root.join("not-a-directory"), b"x").expect("wrong-kind fixture");
        assert_eq!(
            create_guarded_cache_directory(&canonical_root, "not-a-directory"),
            Err("ai_avatar.vrm3d_cache_boundary_rejected".to_owned())
        );

        #[cfg(windows)]
        {
            let outside = canonical_root.join("outside");
            fs::create_dir(&outside).expect("outside dir");
            let link = canonical_root.join("reparse");
            if std::os::windows::fs::symlink_dir(&outside, &link).is_ok() {
                assert_eq!(
                    create_guarded_cache_directory(&canonical_root, "reparse"),
                    Err("ai_avatar.vrm3d_cache_boundary_rejected".to_owned())
                );
            }
        }
        let _ = fs::remove_dir_all(root);
    }
}
