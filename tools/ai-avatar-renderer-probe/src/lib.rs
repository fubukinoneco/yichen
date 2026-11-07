mod layered_window;
mod model;
mod renderer;

use std::{
    env,
    io::{self, BufRead, Write},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::json;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition},
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId, WindowLevel},
};

use crate::renderer::{PoseFrame, Renderer, RequestedMode};

const DEFAULT_WATCHDOG_MS: u64 = 300_000;
const MAX_WATCHDOG_MS: u64 = 3_600_000;
const MAX_SELF_TEST_FRAMES: u64 = 10_000;
const MAX_CONTROL_LINE_BYTES: usize = 4 * 1024;

enum Command {
    Probe(RequestedMode),
    ValidateModel(PathBuf),
    Host(HostOptions),
}

struct HostOptions {
    mode: RequestedMode,
    model_path: PathBuf,
    frame_limit: Option<u64>,
    watchdog_ms: u64,
    hidden: bool,
    capture_path: Option<PathBuf>,
    quality: Quality,
    scale: f32,
    idle_motion: bool,
    fixed_mouth_animation: bool,
    always_on_top: bool,
    initial_position: Option<(i32, i32)>,
    self_test_action: Option<FixedAction>,
    self_test_mouth_open: Option<bool>,
}

#[derive(Clone, Debug)]
enum UserEvent {
    Shutdown(String),
    Action(FixedAction),
    Mouth(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Quality {
    Low,
    Balanced,
    High,
}

impl Quality {
    const fn frame_interval(self, mode: RequestedMode) -> Duration {
        let fps = match (mode, self) {
            (RequestedMode::Cpu, Self::Low) => 8,
            (RequestedMode::Cpu, Self::Balanced) => 12,
            (RequestedMode::Cpu, Self::High) => 16,
            (RequestedMode::Gpu, Self::Low) => 20,
            (RequestedMode::Gpu, Self::Balanced) => 30,
            (RequestedMode::Gpu, Self::High) => 45,
        };
        Duration::from_millis(1_000 / fps)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FixedAction {
    Idle,
    Wave,
    Nod,
    Think,
    Reply,
}

impl FixedAction {
    const fn duration(self) -> Duration {
        Duration::from_millis(match self {
            Self::Idle => 900,
            Self::Wave => 1_600,
            Self::Nod => 1_100,
            Self::Think => 1_800,
            Self::Reply => 1_400,
        })
    }

    const fn command_name(self) -> &'static str {
        match self {
            Self::Idle => "vrm3d.idle",
            Self::Wave => "vrm3d.wave",
            Self::Nod => "vrm3d.nod",
            Self::Think => "vrm3d.think",
            Self::Reply => "vrm3d.reply",
        }
    }
}

fn apply_fixed_action_pose(pose: &mut PoseFrame, action: FixedAction, progress: f32) {
    let progress = progress.clamp(0.0, 1.0);
    let eased = (progress * std::f32::consts::PI).sin();
    match action {
        FixedAction::Idle => pose.body_bob += eased * 0.008,
        FixedAction::Wave => {
            pose.left_arm_raise_radians = eased * 2.05;
            pose.left_forearm_wave_radians =
                eased * (0.72 + (progress * std::f32::consts::TAU * 3.0).sin() * 0.22);
            pose.body_tilt_radians -= eased * 0.025;
            pose.happy = eased * 0.55;
        }
        FixedAction::Nod => {
            pose.head_nod_radians = eased * (progress * std::f32::consts::TAU * 2.0).sin() * 0.22;
        }
        FixedAction::Think => {
            pose.head_tilt_radians = eased * 0.15;
            pose.relaxed = eased * 0.45;
        }
        FixedAction::Reply => {
            pose.body_bob += eased * 0.012;
            pose.head_nod_radians = eased * (progress * std::f32::consts::TAU).sin() * 0.08;
            pose.open_arms_radians = eased * 0.42;
            pose.happy = eased * 0.5;
        }
    }
}

struct HostApplication {
    options: HostOptions,
    model: Option<model::Model>,
    renderer: Option<Renderer>,
    window: Option<Arc<Window>>,
    window_id: Option<WindowId>,
    rendered_frames: u64,
    next_frame_at: Instant,
    exit_reason: Option<String>,
    fatal_error: Option<String>,
    active_action: Option<(FixedAction, Instant)>,
    scripted_mouth_open: bool,
    animation_epoch: Instant,
    pending_position: Option<(i32, i32)>,
    last_position_report_at: Instant,
    occluded: bool,
    zero_sized: bool,
}

impl HostApplication {
    fn new(options: HostOptions, model: model::Model) -> Self {
        Self {
            options,
            model: Some(model),
            renderer: None,
            window: None,
            window_id: None,
            rendered_frames: 0,
            next_frame_at: Instant::now(),
            exit_reason: None,
            fatal_error: None,
            active_action: None,
            scripted_mouth_open: false,
            animation_epoch: Instant::now(),
            pending_position: None,
            last_position_report_at: Instant::now(),
            occluded: false,
            zero_sized: false,
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: String) {
        print_json(json!({
            "event": "fatal",
            "ok": false,
            "error": error,
        }));
        self.fatal_error = Some(error);
        self.exit_reason = Some("fatal".to_owned());
        event_loop.exit();
    }

    fn request_exit(&mut self, event_loop: &ActiveEventLoop, reason: impl Into<String>) {
        if self.exit_reason.is_none() {
            self.exit_reason = Some(reason.into());
        }
        event_loop.exit();
    }

    fn current_pose(&mut self, now: Instant) -> PoseFrame {
        let idle_seconds = now
            .saturating_duration_since(self.animation_epoch)
            .as_secs_f32();
        let mut pose = PoseFrame::default();
        if self.options.idle_motion {
            pose.body_bob = (idle_seconds * 2.1).sin() * 0.004;
            pose.body_tilt_radians = (idle_seconds * 0.65).sin() * 0.008;
        }
        let scripted_mouth_open = self
            .options
            .self_test_mouth_open
            .unwrap_or(self.scripted_mouth_open);
        if let Some(action) = self.options.self_test_action {
            apply_fixed_action_pose(&mut pose, action, 0.375);
            apply_scripted_mouth(
                &mut pose,
                self.options.fixed_mouth_animation,
                scripted_mouth_open,
            );
            return pose;
        }
        let Some((action, started_at)) = self.active_action else {
            apply_scripted_mouth(
                &mut pose,
                self.options.fixed_mouth_animation,
                scripted_mouth_open,
            );
            return pose;
        };
        let duration = action.duration().as_secs_f32();
        let progress = now.saturating_duration_since(started_at).as_secs_f32() / duration;
        if progress >= 1.0 {
            self.active_action = None;
            print_json(json!({
                "event": "action_finished",
                "ok": true,
                "action": action.command_name(),
            }));
            apply_scripted_mouth(
                &mut pose,
                self.options.fixed_mouth_animation,
                scripted_mouth_open,
            );
            return pose;
        }
        apply_fixed_action_pose(&mut pose, action, progress);
        apply_scripted_mouth(
            &mut pose,
            self.options.fixed_mouth_animation,
            scripted_mouth_open,
        );
        pose
    }
}

impl ApplicationHandler<UserEvent> for HostApplication {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let mut attributes = Window::default_attributes()
            .with_title("Yichen AI Avatar Renderer")
            .with_inner_size(LogicalSize::new(420.0, 720.0))
            // Per-pixel transparency is provided by UpdateLayeredWindow.
            // Winit's DWM blur path conflicts with repeated layered updates.
            .with_transparent(false)
            .with_decorations(false)
            .with_resizable(false)
            .with_window_level(if self.options.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            })
            .with_visible(!self.options.hidden)
            .with_active(false);
        if let Some((x, y)) = self.options.initial_position {
            attributes = attributes.with_position(PhysicalPosition::new(x, y));
        }
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fail(
                    event_loop,
                    format!("cannot create transparent window: {error}"),
                );
                return;
            }
        };
        let model = match self.model.take() {
            Some(model) => model,
            None => {
                self.fail(event_loop, "model was already consumed".to_owned());
                return;
            }
        };
        let model_summary = model.summary.clone();
        let mut renderer = match pollster::block_on(Renderer::new(
            Arc::clone(&window),
            self.options.mode,
            model,
            self.options.scale,
        )) {
            Ok(renderer) => renderer,
            Err(error) => {
                self.fail(event_loop, error);
                return;
            }
        };
        if let Err(error) = renderer.resize(window.inner_size()) {
            self.fail(event_loop, error);
            return;
        }

        let runtime_summary = renderer.summary().clone();
        self.window_id = Some(window.id());
        self.window = Some(Arc::clone(&window));
        self.renderer = Some(renderer);
        let first_pose = self.current_pose(Instant::now());
        let first_frame = match self
            .renderer
            .as_mut()
            .map(|renderer| renderer.render(first_pose))
        {
            Some(Ok(report)) => report,
            Some(Err(error)) => {
                self.fail(event_loop, error);
                return;
            }
            None => {
                self.fail(event_loop, "renderer was not retained".to_owned());
                return;
            }
        };
        if let Some(Err(error)) = self
            .renderer
            .as_ref()
            .map(renderer::Renderer::verify_alpha_hit_test)
        {
            self.fail(event_loop, error);
            return;
        }
        self.rendered_frames = 1;
        self.next_frame_at = Instant::now()
            + match self.options.mode {
                RequestedMode::Cpu => Duration::from_millis(100),
                RequestedMode::Gpu => Duration::from_millis(34),
            };
        print_json(json!({
            "event": "ready",
            "ok": true,
            "process_id": std::process::id(),
            "model": model_summary,
            "runtime": runtime_summary,
            "transparent_hit_test_verified": true,
            "rendered_frames": self.rendered_frames,
            "first_frame": first_frame,
            "capture_path": self.options.capture_path.as_ref(),
            "control": {
                "stdin_commands": ["shutdown", "{\"command\":\"shutdown\"}"],
                "watchdog_ms": self.options.watchdog_ms,
                "actions": [
                    "vrm3d.idle",
                    "vrm3d.wave",
                    "vrm3d.nod",
                    "vrm3d.think",
                    "vrm3d.reply"
                ],
            },
        }));
        if self
            .options
            .frame_limit
            .is_some_and(|limit| self.rendered_frames >= limit)
        {
            self.request_exit(event_loop, "frame_limit");
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Shutdown(reason) => self.request_exit(event_loop, reason),
            UserEvent::Action(action) => {
                self.active_action = Some((action, Instant::now()));
                self.next_frame_at = Instant::now();
                print_json(json!({
                    "event": "action_started",
                    "ok": true,
                    "action": action.command_name(),
                }));
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            UserEvent::Mouth(open) => {
                self.scripted_mouth_open = open;
                self.next_frame_at = Instant::now();
                if !rendering_suspended(self.options.hidden, self.occluded, self.zero_sized)
                    && let Some(window) = self.window.as_ref()
                {
                    window.request_redraw();
                }
                print_json(json!({
                    "event": "mouth_changed",
                    "ok": true,
                    "open": open,
                }));
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if Some(window_id) != self.window_id {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.request_exit(event_loop, "window_close"),
            WindowEvent::Resized(size) => {
                self.zero_sized = size.width == 0 || size.height == 0;
                if !self.zero_sized
                    && let Some(renderer) = self.renderer.as_mut()
                    && let Err(error) = renderer.resize(size)
                {
                    self.fail(event_loop, error);
                    return;
                }
                if !self.zero_sized && !self.occluded {
                    self.next_frame_at = Instant::now();
                    if let Some(window) = self.window.as_ref() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if !occluded && !self.zero_sized {
                    self.next_frame_at = Instant::now();
                    if let Some(window) = self.window.as_ref() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::Moved(position) => {
                self.pending_position = Some((position.x, position.y));
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if !self.options.hidden => {
                if let Some(window) = self.window.as_ref()
                    && let Err(error) = window.drag_window()
                {
                    print_json(json!({
                        "event": "warning",
                        "ok": false,
                        "code": "drag_window_failed",
                        "error": error.to_string(),
                    }));
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed()
                    && event.physical_key == PhysicalKey::Code(KeyCode::Escape) =>
            {
                self.request_exit(event_loop, "escape");
            }
            WindowEvent::RedrawRequested => {
                if rendering_suspended(self.options.hidden, self.occluded, self.zero_sized) {
                    return;
                }
                let pose = self.current_pose(Instant::now());
                let Some(renderer) = self.renderer.as_mut() else {
                    return;
                };
                match renderer.render(pose) {
                    Ok(report) => {
                        self.rendered_frames = self.rendered_frames.saturating_add(1);
                        if self.options.frame_limit.is_some() {
                            print_json(json!({
                                "event": "frame",
                                "ok": true,
                                "frame": self.rendered_frames,
                                "report": report,
                            }));
                        }
                        if self
                            .options
                            .frame_limit
                            .is_some_and(|limit| self.rendered_frames >= limit)
                        {
                            self.request_exit(event_loop, "frame_limit");
                        }
                    }
                    Err(error) => self.fail(event_loop, error),
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.exit_reason.is_some() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.last_position_report_at) >= Duration::from_millis(100)
            && let Some((x, y)) = self.pending_position.take()
        {
            self.last_position_report_at = now;
            print_json(json!({
                "event": "position",
                "ok": true,
                "x": x,
                "y": y,
            }));
        }

        if self.options.hidden
            && let Some(limit) = self.options.frame_limit
            && self.rendered_frames < limit
        {
            let now = Instant::now();
            if now >= self.next_frame_at {
                let pose = self.current_pose(now);
                let result = self
                    .renderer
                    .as_mut()
                    .ok_or_else(|| "renderer was not retained".to_owned())
                    .and_then(|renderer| renderer.render(pose));
                match result {
                    Ok(report) => {
                        self.rendered_frames = self.rendered_frames.saturating_add(1);
                        print_json(json!({
                            "event": "frame",
                            "ok": true,
                            "frame": self.rendered_frames,
                            "report": report,
                        }));
                    }
                    Err(error) => {
                        self.fail(event_loop, error);
                        return;
                    }
                }
                self.next_frame_at = now + self.options.quality.frame_interval(self.options.mode);
                if self.rendered_frames >= limit {
                    self.request_exit(event_loop, "frame_limit");
                    return;
                }
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame_at));
            return;
        }

        if rendering_suspended(self.options.hidden, self.occluded, self.zero_sized) {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        let animation_active = self.options.idle_motion || self.active_action.is_some();
        if let Some(window) = self.window.as_ref()
            && (self
                .options
                .frame_limit
                .is_some_and(|limit| self.rendered_frames < limit)
                || animation_active)
        {
            if now >= self.next_frame_at {
                window.request_redraw();
                let frame_interval = self.options.quality.frame_interval(self.options.mode);
                self.next_frame_at = now + frame_interval;
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame_at));
            return;
        }
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        let capture_error = self.options.capture_path.as_ref().and_then(|path| {
            self.renderer
                .as_ref()
                .ok_or_else(|| "renderer was not retained".to_owned())
                .and_then(|renderer| renderer.save_last_frame(path))
                .err()
        });
        let cleanup = self.renderer.take().map(Renderer::shutdown);
        self.window = None;
        print_json(json!({
            "event": "stopped",
            "ok": self.fatal_error.is_none()
                && capture_error.is_none()
                && cleanup.as_ref().is_none_or(|report| report.device_idle),
            "reason": self.exit_reason.as_deref().unwrap_or("event_loop_exit"),
            "rendered_frames": self.rendered_frames,
            "cleanup": cleanup,
            "capture_error": capture_error,
            "fatal_error": self.fatal_error,
        }));
    }
}

pub fn run_cli() -> ExitCode {
    let command = match parse_command() {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };

    match command {
        Command::Probe(mode) => run_probe(mode),
        Command::ValidateModel(path) => run_model_validation(path),
        Command::Host(options) => run_host(options),
    }
}

pub fn is_embedded_renderer_invocation() -> bool {
    env::args()
        .nth(1)
        .is_some_and(|argument| argument == "--vrm3d-renderer")
}

pub fn run_embedded_renderer_and_exit() -> ! {
    let code = run_cli();
    std::process::exit(if code == ExitCode::SUCCESS { 0 } else { 1 });
}

fn run_probe(mode: RequestedMode) -> ExitCode {
    let report = pollster::block_on(renderer::probe(mode));
    print_json(serde_json::to_value(&report).unwrap_or_else(|error| {
        json!({
            "ok": false,
            "requested_mode": mode,
            "error": format!("cannot serialize probe report: {error}"),
        })
    }));
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_model_validation(path: PathBuf) -> ExitCode {
    match model::load(&path) {
        Ok(model) => {
            print_json(json!({
                "ok": true,
                "model": model.summary,
            }));
            ExitCode::SUCCESS
        }
        Err(error) => {
            print_json(json!({
                "ok": false,
                "error": error,
            }));
            ExitCode::FAILURE
        }
    }
}

fn run_host(options: HostOptions) -> ExitCode {
    let model = match model::load(&options.model_path) {
        Ok(model) => model,
        Err(error) => {
            print_json(json!({
                "event": "fatal",
                "ok": false,
                "error": error,
            }));
            return ExitCode::FAILURE;
        }
    };
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            print_json(json!({
                "event": "fatal",
                "ok": false,
                "error": format!("cannot create window event loop: {error}"),
            }));
            return ExitCode::FAILURE;
        }
    };
    let proxy = event_loop.create_proxy();
    spawn_stdin_control(proxy.clone());
    if options.watchdog_ms != 0 {
        spawn_watchdog(proxy, options.watchdog_ms);
    }
    let mut application = HostApplication::new(options, model);
    if let Err(error) = event_loop.run_app(&mut application) {
        print_json(json!({
            "event": "fatal",
            "ok": false,
            "error": format!("window event loop failed: {error}"),
        }));
        return ExitCode::FAILURE;
    }
    if application.fatal_error.is_some() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn spawn_stdin_control(proxy: EventLoopProxy<UserEvent>) {
    thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut stdin = stdin.lock();
        loop {
            let line = match read_bounded_control_line(&mut stdin, MAX_CONTROL_LINE_BYTES) {
                Ok(ControlLine::Line(line)) => line,
                Ok(ControlLine::Eof) => break,
                Ok(ControlLine::TooLong) => {
                    let _ = proxy.send_event(UserEvent::Shutdown(
                        "stdin_control_line_too_large".to_owned(),
                    ));
                    break;
                }
                Err(_) => {
                    let _ = proxy.send_event(UserEvent::Shutdown("stdin_error".to_owned()));
                    break;
                }
            };
            let Ok(line) = String::from_utf8(line) else {
                print_json(json!({
                    "event": "command_rejected",
                    "ok": false,
                    "code": "control_not_utf8",
                }));
                continue;
            };
            let trimmed = line.trim();
            let parsed = serde_json::from_str::<serde_json::Value>(trimmed).ok();
            let command = parsed
                .as_ref()
                .and_then(|value| value.get("command"))
                .and_then(serde_json::Value::as_str);
            let is_shutdown = trimmed.eq_ignore_ascii_case("shutdown")
                || command.is_some_and(|command| command.eq_ignore_ascii_case("shutdown"));
            if is_shutdown {
                let _ = proxy.send_event(UserEvent::Shutdown("stdin_shutdown".to_owned()));
                break;
            }
            if command == Some("action") {
                let action = parsed
                    .as_ref()
                    .and_then(|value| value.get("action"))
                    .and_then(serde_json::Value::as_str)
                    .and_then(parse_fixed_action);
                if let Some(action) = action {
                    let _ = proxy.send_event(UserEvent::Action(action));
                } else {
                    print_json(json!({
                        "event": "command_rejected",
                        "ok": false,
                        "code": "unsupported_action",
                    }));
                }
            } else if command == Some("mouth") {
                if let Some(open) = parsed
                    .as_ref()
                    .and_then(|value| value.get("open"))
                    .and_then(serde_json::Value::as_bool)
                {
                    let _ = proxy.send_event(UserEvent::Mouth(open));
                } else {
                    print_json(json!({
                        "event": "command_rejected",
                        "ok": false,
                        "code": "invalid_mouth_state",
                    }));
                }
            }
        }
        let _ = proxy.send_event(UserEvent::Shutdown("stdin_eof".to_owned()));
    });
}

#[derive(Debug, Eq, PartialEq)]
enum ControlLine {
    Eof,
    Line(Vec<u8>),
    TooLong,
}

fn read_bounded_control_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<ControlLine> {
    let mut line = Vec::with_capacity(max_bytes.min(1_024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                ControlLine::Eof
            } else {
                ControlLine::Line(line)
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consume = newline.map_or(available.len(), |index| index + 1);
        if line.len().saturating_add(consume) > max_bytes {
            reader.consume(consume);
            return Ok(ControlLine::TooLong);
        }
        line.extend_from_slice(&available[..consume]);
        reader.consume(consume);
        if newline.is_some() {
            return Ok(ControlLine::Line(line));
        }
    }
}

fn parse_fixed_action(value: &str) -> Option<FixedAction> {
    match value {
        "vrm3d.idle" => Some(FixedAction::Idle),
        "vrm3d.wave" => Some(FixedAction::Wave),
        "vrm3d.nod" => Some(FixedAction::Nod),
        "vrm3d.think" => Some(FixedAction::Think),
        "vrm3d.reply" => Some(FixedAction::Reply),
        _ => None,
    }
}

fn apply_scripted_mouth(pose: &mut PoseFrame, enabled: bool, open: bool) {
    pose.mouth_open = if enabled && open { 0.85 } else { 0.0 };
}

fn rendering_suspended(hidden: bool, occluded: bool, zero_sized: bool) -> bool {
    !hidden && (occluded || zero_sized)
}

fn spawn_watchdog(proxy: EventLoopProxy<UserEvent>, watchdog_ms: u64) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(watchdog_ms));
        let _ = proxy.send_event(UserEvent::Shutdown("watchdog".to_owned()));
    });
}

fn parse_command() -> Result<Command, String> {
    let mut args = env::args().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|argument| argument == "--vrm3d-renderer")
    {
        let _ = args.next();
        // The desktop executable re-enters this CLI as its managed renderer
        // child, so production uses one deterministic packaged artifact.
    }
    let command = args.next().ok_or_else(usage)?;
    match command.as_str() {
        "cpu" => no_more_args(args).map(|()| Command::Probe(RequestedMode::Cpu)),
        "gpu" => no_more_args(args).map(|()| Command::Probe(RequestedMode::Gpu)),
        "probe" => {
            let mode = parse_mode(args.next().as_deref())?;
            no_more_args(args)?;
            Ok(Command::Probe(mode))
        }
        "validate-model" => {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| "validate-model requires a VRM path".to_owned())?;
            no_more_args(args)?;
            Ok(Command::ValidateModel(path))
        }
        "host" => parse_host(args).map(Command::Host),
        _ => Err(format!("unsupported command {command:?}\n{}", usage())),
    }
}

fn parse_host(mut args: impl Iterator<Item = String>) -> Result<HostOptions, String> {
    let mode = parse_mode(args.next().as_deref())?;
    let model_path = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| "host requires a VRM path".to_owned())?;
    let mut frame_limit = None;
    let mut watchdog_ms = DEFAULT_WATCHDOG_MS;
    let mut hidden = false;
    let mut capture_path = None;
    let mut quality = Quality::Low;
    let mut scale = 1.0_f32;
    let mut idle_motion = false;
    let mut fixed_mouth_animation = true;
    let mut always_on_top = true;
    let mut initial_position = None;
    let mut self_test_action = None;
    let mut self_test_mouth_open = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--frames" => {
                let value = parse_u64_flag("--frames", args.next())?;
                if value == 0 || value > MAX_SELF_TEST_FRAMES {
                    return Err(format!(
                        "--frames must be between 1 and {MAX_SELF_TEST_FRAMES}"
                    ));
                }
                frame_limit = Some(value);
            }
            "--watchdog-ms" => {
                let value = parse_u64_flag("--watchdog-ms", args.next())?;
                if value != 0 && !(1_000..=MAX_WATCHDOG_MS).contains(&value) {
                    return Err(format!(
                        "--watchdog-ms must be 0 or between 1000 and {MAX_WATCHDOG_MS}"
                    ));
                }
                watchdog_ms = value;
            }
            "--hidden" => hidden = true,
            "--capture" => {
                capture_path = Some(
                    args.next()
                        .map(PathBuf::from)
                        .ok_or_else(|| "--capture requires an output PNG path".to_owned())?,
                );
            }
            "--quality" => {
                quality = match args.next().as_deref() {
                    Some("low") => Quality::Low,
                    Some("balanced") => Quality::Balanced,
                    Some("high") => Quality::High,
                    Some(value) => {
                        return Err(format!(
                            "unsupported --quality value {value:?}; expected low, balanced, or high"
                        ));
                    }
                    None => return Err("--quality requires a value".to_owned()),
                };
            }
            "--scale" => {
                scale = parse_f32_flag("--scale", args.next())?;
                if !(0.25..=4.0).contains(&scale) {
                    return Err("--scale must be between 0.25 and 4.0".to_owned());
                }
            }
            "--idle-motion" => idle_motion = parse_bool_flag("--idle-motion", args.next())?,
            "--fixed-mouth-animation" => {
                fixed_mouth_animation = parse_bool_flag("--fixed-mouth-animation", args.next())?;
            }
            "--always-on-top" => {
                always_on_top = parse_bool_flag("--always-on-top", args.next())?;
            }
            "--position" => {
                let x = parse_i32_flag("--position", args.next())?;
                let y = parse_i32_flag("--position", args.next())?;
                if x.unsigned_abs() > 1_000_000 || y.unsigned_abs() > 1_000_000 {
                    return Err("--position coordinates exceed the desktop bound".to_owned());
                }
                initial_position = Some((x, y));
            }
            "--self-test-action" => {
                let action = args
                    .next()
                    .ok_or_else(|| "--self-test-action requires a fixed action".to_owned())?;
                self_test_action =
                    Some(parse_fixed_action(&action).ok_or_else(|| {
                        format!("unsupported --self-test-action value {action:?}")
                    })?);
            }
            "--self-test-mouth-open" => {
                self_test_mouth_open =
                    Some(parse_bool_flag("--self-test-mouth-open", args.next())?);
            }
            _ => return Err(format!("unsupported host option {argument:?}\n{}", usage())),
        }
    }
    if (self_test_action.is_some() || self_test_mouth_open.is_some())
        && (!hidden || frame_limit.is_none())
    {
        return Err(
            "self-test pose flags require both --hidden and --frames to prevent production use"
                .to_owned(),
        );
    }
    Ok(HostOptions {
        mode,
        model_path,
        frame_limit,
        watchdog_ms,
        hidden,
        capture_path,
        quality,
        scale,
        idle_motion,
        fixed_mouth_animation,
        always_on_top,
        initial_position,
        self_test_action,
        self_test_mouth_open,
    })
}

fn parse_mode(value: Option<&str>) -> Result<RequestedMode, String> {
    match value {
        Some("cpu") => Ok(RequestedMode::Cpu),
        Some("gpu") => Ok(RequestedMode::Gpu),
        Some(value) => Err(format!(
            "unsupported renderer mode {value:?}; expected cpu or gpu"
        )),
        None => Err("renderer mode is required; expected cpu or gpu".to_owned()),
    }
}

fn parse_u64_flag(name: &str, value: Option<String>) -> Result<u64, String> {
    let value = value.ok_or_else(|| format!("{name} requires an integer value"))?;
    value
        .parse()
        .map_err(|error| format!("invalid {name} value {value:?}: {error}"))
}

fn parse_f32_flag(name: &str, value: Option<String>) -> Result<f32, String> {
    let value = value.ok_or_else(|| format!("{name} requires a decimal value"))?;
    let parsed = value
        .parse::<f32>()
        .map_err(|error| format!("invalid {name} value {value:?}: {error}"))?;
    if parsed.is_finite() {
        Ok(parsed)
    } else {
        Err(format!("{name} must be finite"))
    }
}

fn parse_i32_flag(name: &str, value: Option<String>) -> Result<i32, String> {
    let value = value.ok_or_else(|| format!("{name} requires an integer value"))?;
    value
        .parse()
        .map_err(|error| format!("invalid {name} value {value:?}: {error}"))
}

fn parse_bool_flag(name: &str, value: Option<String>) -> Result<bool, String> {
    match value.as_deref() {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(value) => Err(format!(
            "invalid {name} value {value:?}; expected true or false"
        )),
        None => Err(format!("{name} requires true or false")),
    }
}

fn no_more_args(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    if let Some(argument) = args.next() {
        Err(format!("unexpected argument {argument:?}\n{}", usage()))
    } else {
        Ok(())
    }
}

fn usage() -> String {
    [
        "usage:",
        "  ai-avatar-renderer-probe <cpu|gpu>",
        "  ai-avatar-renderer-probe probe <cpu|gpu>",
        "  ai-avatar-renderer-probe validate-model <model.vrm>",
        "  ai-avatar-renderer-probe host <cpu|gpu> <model.vrm> [--quality low|balanced|high] [--scale 0.25..4] [--idle-motion true|false] [--fixed-mouth-animation true|false] [--always-on-top true|false] [--position X Y] [--frames N] [--watchdog-ms N] [--hidden] [--capture frame.png] [--self-test-action vrm3d.ACTION] [--self-test-mouth-open true|false]",
    ]
    .join("\n")
}

fn print_json(value: serde_json::Value) {
    let serialized = serde_json::to_string(&value).unwrap_or_else(|error| {
        format!(
            "{{\"ok\":false,\"error\":\"cannot serialize output: {}\"}}",
            error
        )
    });
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{serialized}");
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    #[test]
    fn scripted_mouth_stays_open_across_frames_until_explicitly_closed() {
        let mut first = PoseFrame::default();
        let mut second = PoseFrame::default();
        apply_scripted_mouth(&mut first, true, true);
        apply_scripted_mouth(&mut second, true, true);
        assert_eq!(first.mouth_open, 0.85);
        assert_eq!(second.mouth_open, 0.85);
        apply_scripted_mouth(&mut second, true, false);
        assert_eq!(second.mouth_open, 0.0);
    }

    #[test]
    fn scripted_mouth_is_disabled_by_renderer_setting() {
        let mut pose = PoseFrame::default();
        apply_scripted_mouth(&mut pose, false, true);
        assert_eq!(pose.mouth_open, 0.0);
    }

    #[test]
    fn control_reader_rejects_an_unterminated_oversized_line() {
        let mut reader =
            BufReader::with_capacity(256, Cursor::new(vec![b'x'; MAX_CONTROL_LINE_BYTES + 1]));
        assert_eq!(
            read_bounded_control_line(&mut reader, MAX_CONTROL_LINE_BYTES)
                .expect("bounded control read"),
            ControlLine::TooLong
        );
    }

    #[test]
    fn visible_occluded_or_zero_sized_windows_suspend_but_hidden_self_tests_do_not() {
        assert!(rendering_suspended(false, true, false));
        assert!(rendering_suspended(false, false, true));
        assert!(!rendering_suspended(false, false, false));
        assert!(!rendering_suspended(true, true, true));
    }
}
