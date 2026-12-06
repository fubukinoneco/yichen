use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use appcontainer_common::base_container_runner::BaseContainerRunner;
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use wxc_common::cmdline::{CommandLineContext, cmdline_from_argv_for_context};
use wxc_common::logger::{Logger, Mode};
use wxc_common::models::{
    ContainerPolicy, ExecutionRequest, FailurePhase, FallbackPolicy, NetworkAction,
    NetworkEgressPolicy, NetworkIngressPolicy, NetworkPolicy, UiPolicy,
};
use wxc_common::sandbox_process::SandboxProcess;

use crate::path_policy::{PolicyPaths, validate};
use crate::wire::{Request, Response, Status};

pub fn probe() -> Response {
    match check_native_deny_capability() {
        Ok(()) => Response::ready(),
        Err(detail) => Response::error(Status::SandboxUnavailable, detail),
    }
}

pub fn run(request: Request) -> Response {
    let deadline = Instant::now() + Duration::from_millis(request.timeout_ms.into());
    let host = match HostLifetime::new(request.host_pid) {
        Ok(host) => host,
        Err(detail) => return Response::error(Status::PolicyDenied, detail),
    };
    let paths = match validate(&request) {
        Ok(paths) => paths,
        Err(detail) => return Response::error(Status::PolicyDenied, detail),
    };
    let native = match native_request(&request, &paths) {
        Ok(native) => native,
        Err(detail) => return Response::error(Status::PolicyDenied, detail),
    };
    if let Err(detail) = check_native_deny_capability() {
        return Response::error(Status::SandboxUnavailable, detail);
    }
    if !host.is_alive() {
        return Response::error(Status::Cancelled, "requesting process has exited");
    }
    if Instant::now() >= deadline {
        return Response::error(Status::TimedOut, "launch deadline elapsed before spawning");
    }
    let mut logger = Logger::new(Mode::Buffer);
    let guard = match BaseContainerRunner::new_yichen_guard_job() {
        // This one-shot helper is itself in the guard. Closing it here would
        // kill the helper before it can send its reply. The kernel closes the
        // sole, non-inheritable handle when this process exits.
        Ok(guard) => Box::leak(Box::new(guard)),
        Err(_) => {
            return Response::error(
                Status::SandboxUnavailable,
                "could not bind the helper to its crash guard Job",
            );
        }
    };
    let child = match BaseContainerRunner::new().spawn_yichen_psec(
        &native,
        &mut logger,
        &paths.executable,
        guard,
    ) {
        Ok(child) => child,
        Err(error) => {
            let detail = if error.failure_phase == FailurePhase::BackendUnavailable {
                // The private patched backend's unavailable errors carry only
                // fixed labels and numeric OS statuses, never request data.
                error.error_message
            } else {
                "PSEC rejected the policy or could not launch the executable in its Job".to_owned()
            };
            return Response::error(Status::SandboxUnavailable, detail);
        }
    };
    // Do not publish MXC's diagnostic log; it may contain command or env data.
    drop(logger);
    let response = monitor(child, &host, deadline, request.max_output_bytes);
    drop(paths);
    response
}

fn check_native_deny_capability() -> Result<(), &'static str> {
    match BaseContainerRunner::probe_yichen_psec() {
        Ok(true) => Ok(()),
        Ok(false) => Err("this Windows build lacks native PSEC deny-path support"),
        Err(_) => Err("this Windows build or token does not expose the required PSEC API"),
    }
}

fn native_request(
    request: &Request,
    paths: &PolicyPaths,
) -> Result<ExecutionRequest, &'static str> {
    let argv: Vec<String> = std::iter::once(paths.executable.clone())
        .chain(request.args.iter().cloned())
        .collect();
    let command = cmdline_from_argv_for_context(&argv, CommandLineContext::WindowsCreateProcess)
        .map_err(|_| "invalid Windows command arguments")?;
    if command.encode_utf16().count() >= 32_767 {
        return Err("Windows command line exceeds size limit");
    }
    // Never pass a parent environment block. The broker can rewrite TEMP
    // and profile variables; the dedicated name identifies our actual grant.
    const SCRATCH_KEYS: [&str; 8] = [
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "YICHEN_COMMAND_SCRATCH",
    ];
    let mut env: Vec<String> = request
        .env
        .iter()
        .filter(|(key, _)| {
            !SCRATCH_KEYS
                .iter()
                .any(|name| name.eq_ignore_ascii_case(key))
        })
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    for key in SCRATCH_KEYS {
        env.push(format!("{key}={}", paths.scratch));
    }
    Ok(ExecutionRequest {
        schema_version: "0.8.0-alpha".to_owned(),
        script_code: command,
        env,
        working_directory: paths.cwd.clone(),
        script_timeout: request.timeout_ms,
        policy: ContainerPolicy {
            readwrite_paths: paths.write.clone(),
            readonly_paths: paths.read.clone(),
            denied_paths: paths.deny.clone(),
            fallback: FallbackPolicy {
                allow_dacl_mutation: false,
            },
            default_network_policy: NetworkPolicy::Block,
            network_egress: Some(NetworkEgressPolicy {
                default: NetworkAction::Deny,
                ..Default::default()
            }),
            network_ingress: Some(NetworkIngressPolicy {
                default: NetworkAction::Deny,
                host_loopback: NetworkAction::Deny,
            }),
            network_specified: true,
            network_mode_specified: true,
            // Permit Win32k initialization needed by Windows PowerShell,
            // retaining all external UI-object/clipboard/input restrictions.
            ui: UiPolicy {
                disable: false,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    })
}

struct HostLifetime(OwnedHandle);

impl HostLifetime {
    fn new(host_pid: u32) -> Result<Self, &'static str> {
        // Bind to the actual parent; a model cannot use another live PID to
        // keep an orphaned helper accepting work after the sidecar exits.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, host_pid) };
        if handle.is_null() {
            return Err("could not bind the requesting process lifetime");
        }
        // SAFETY: OpenProcess returned a new owned handle.
        let host = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        if parent_pid() != Some(host_pid) || !host.is_alive() {
            return Err("requesting PID is not the live parent of the helper");
        }
        Ok(host)
    }

    fn is_alive(&self) -> bool {
        // SAFETY: handle has SYNCHRONIZE and remains owned by the helper.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
}

fn parent_pid() -> Option<u32> {
    // SAFETY: this snapshot contains process metadata only, not process memory.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return None;
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut found = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.th32ProcessID == std::process::id() {
            return Some(entry.th32ParentProcessID);
        }
        found = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    None
}

#[derive(Default)]
struct Captured {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    limited: bool,
    io_error: bool,
}

impl Captured {
    fn append(&mut self, bytes: &[u8], stderr: bool, limit: usize) -> bool {
        let available = limit - self.stdout.len() - self.stderr.len();
        let count = bytes.len().min(available);
        let target = if stderr {
            &mut self.stderr
        } else {
            &mut self.stdout
        };
        target.extend_from_slice(&bytes[..count]);
        self.limited |= count != bytes.len();
        !self.limited
    }
}

fn reader(
    mut pipe: Box<dyn Read + Send>,
    captured: Arc<Mutex<Captured>>,
    limit: usize,
    stderr: bool,
    progress: mpsc::Sender<()>,
) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().spawn(move || {
        let mut buffer = [0; 8192];
        loop {
            let count = match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    captured.lock().expect("capture mutex").io_error = true;
                    break;
                }
            };
            if !captured
                .lock()
                .expect("capture mutex")
                .append(&buffer[..count], stderr, limit)
            {
                break;
            }
        }
        let _ = progress.send(());
    })
}

fn monitor(
    mut child: Box<dyn SandboxProcess>,
    host: &HostLifetime,
    deadline: Instant,
    limit: usize,
) -> Response {
    drop(child.take_stdin()); // The untrusted child always sees EOF.
    let (Some(stdout), Some(stderr)) = (child.take_stdout(), child.take_stderr()) else {
        return Response::error(
            Status::InternalError,
            "PSEC did not provide isolated output pipes",
        );
    };
    let closers = (child.stdout_closer(), child.stderr_closer());
    let captured = Arc::new(Mutex::new(Captured::default()));
    let (progress, wakeup) = mpsc::channel();
    let stdout = match reader(stdout, captured.clone(), limit, false, progress.clone()) {
        Ok(reader) => reader,
        Err(_) => return Response::error(Status::InternalError, "could not start stdout capture"),
    };
    let stderr = match reader(stderr, captured.clone(), limit, true, progress) {
        Ok(reader) => reader,
        Err(_) => return Response::error(Status::InternalError, "could not start stderr capture"),
    };

    let (mut status, mut code) = loop {
        let snapshot = captured.lock().expect("capture mutex");
        if snapshot.limited {
            break (Status::OutputLimited, None);
        }
        if snapshot.io_error {
            break (Status::InternalError, None);
        }
        drop(snapshot);
        if !host.is_alive() {
            break (Status::Cancelled, None);
        }
        match child.try_wait() {
            Ok(Some(code)) => break (Status::Exited, Some(code)),
            Err(_) => break (Status::InternalError, None),
            Ok(None) => {}
        }
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break (Status::TimedOut, None);
        };
        // Output limit/pipe closure wakes this early, otherwise check the
        // process and parent at a bounded interval.
        let tick = left.min(Duration::from_millis(20));
        if wakeup.recv_timeout(tick) == Err(mpsc::RecvTimeoutError::Disconnected) {
            thread::sleep(tick);
        }
    };

    // Strict upstream patch terminates and verifies zero Job members even
    // on ordinary foreground exit. Dropping then releases PSEC.
    if child.kill().is_err() {
        return Response::error(
            Status::InternalError,
            "could not confirm the sandbox Job drained",
        );
    }
    drop(child);
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while !(stdout.is_finished() && stderr.is_finished()) {
        let Some(left) = drain_deadline.checked_duration_since(Instant::now()) else {
            if let Some(closer) = closers.0 {
                closer.close();
            }
            if let Some(closer) = closers.1 {
                closer.close();
            }
            return Response::error(
                Status::InternalError,
                "output pipes did not drain after Job termination",
            );
        };
        let _ = wakeup.recv_timeout(left);
    }
    if stdout.join().is_err() || stderr.join().is_err() {
        return Response::error(Status::InternalError, "output capture failed");
    }
    let captured = captured.lock().expect("capture mutex");
    if status == Status::InternalError || captured.io_error {
        return Response::error(Status::InternalError, "command supervision failed");
    }
    if captured.limited && status == Status::Exited {
        status = Status::OutputLimited;
        code = None;
    }
    Response::completed(status, code, &captured.stdout, &captured.stderr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_limit_is_combined_and_preserves_raw_bytes() {
        let mut captured = Captured::default();
        assert!(captured.append(b"a\xff", false, 3));
        assert!(captured.append(b"b", true, 3));
        assert!(!captured.append(b"c", false, 3));
        assert_eq!(&captured.stdout, b"a\xff");
        assert_eq!(&captured.stderr, b"b");
    }
}
