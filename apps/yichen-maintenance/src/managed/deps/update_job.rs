use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::{EXPECTED_DEPENDENCY_BUILD, INSTALL_SHUTDOWN_UNCONFIRMED, INSTALL_TIMEOUT,
    INSTALL_TIMEOUT_EXIT, ManagedContext, SOVITS_FAMILY};
use crate::MaintenanceResult;
use crate::manifest::{HELPER_PATH, PortableRelease, fast_program};

const MAX_TAIL: usize = 24 * 1024;
const MAX_HELPER_BYTES: u64 = 256 * 1024 * 1024;
const DRAIN_GRACE: Duration = Duration::from_secs(2);
const LAUNCH_FAILED: &str = "maintenance.dependencies.launch_failed";
const OBSERVATION_FAILED: &str = "maintenance.dependencies.job_observation_failed";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Running,
    Succeeded,
    Failed,
}

#[derive(Serialize)]
pub struct UpdateJobView {
    phase: Phase,
    output: String,
    output_truncated: bool,
    output_incomplete: bool,
    exit_code: Option<i32>,
    code: Option<&'static str>,
}

struct JobState {
    phase: Phase,
    tail: VecDeque<u8>,
    output_truncated: bool,
    output_incomplete: bool,
    exit_code: Option<i32>,
    code: Option<&'static str>,
}

impl Default for JobState {
    fn default() -> Self {
        Self {
            phase: Phase::Running,
            tail: VecDeque::new(),
            output_truncated: false,
            output_incomplete: false,
            exit_code: None,
            code: None,
        }
    }
}

impl JobState {
    fn append(&mut self, data: &[u8]) {
        if self.phase != Phase::Running {
            return;
        }
        let drop_prefix = (self.tail.len() + data.len()).saturating_sub(MAX_TAIL);
        let discard_old = drop_prefix.min(self.tail.len());
        if drop_prefix != 0 {
            self.output_truncated = true;
            self.tail.drain(..discard_old);
        }
        self.tail.extend(&data[drop_prefix - discard_old..]);
    }

    fn view(&self) -> UpdateJobView {
        let raw: Vec<_> = self.tail.iter().copied().collect();
        let lossless_tail = String::from_utf8_lossy(&raw);
        let mut output: String = lossless_tail
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            .collect();
        let mut start = output.len().saturating_sub(MAX_TAIL);
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
        UpdateJobView {
            phase: self.phase,
            output,
            output_truncated: self.output_truncated || start != 0,
            output_incomplete: self.output_incomplete,
            exit_code: self.exit_code,
            code: self.code,
        }
    }
}

pub struct UpdateJob(Arc<Mutex<JobState>>);

impl UpdateJob {
    pub fn start(context: &ManagedContext) -> MaintenanceResult<Self> {
        let release = PortableRelease::read(&context.resource_root)?;
        release.validate_update_package()?;
        if release.build_id.as_deref() != Some(&context.build_id) {
            return Err("maintenance.managed.active_build_changed".into());
        }
        if !release.program_files.iter().any(|file| {
            file.path == HELPER_PATH && (1..=MAX_HELPER_BYTES).contains(&file.size_bytes)
        }) {
            return Err("maintenance.dependencies.helper_invalid".into());
        }
        let pinned = fast_program::bind_member(&release, &context.resource_root, HELPER_PATH)?;
        let mut command = Command::new(context.resource_root.join(HELPER_PATH));
        command
            .arg("update-deps")
            .arg(&context.installation_root)
            .arg(SOVITS_FAMILY)
            .arg("--non-interactive")
            .current_dir(&context.installation_root)
            .env(EXPECTED_DEPENDENCY_BUILD, &context.build_id);
        Self::spawn(command, pinned)
    }

    fn spawn(mut command: Command, pinned: impl Send + 'static) -> MaintenanceResult<Self> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let job = Arc::new(Mutex::new(JobState::default()));
        let worker = Arc::clone(&job);
        std::thread::Builder::new()
            .name("dependency-update".into())
            .spawn(move || {
                let child = command.spawn();
                drop(pinned);
                match child {
                    Ok(child) => observe(child, worker),
                    Err(_) => finish(&worker, None, false, Some(LAUNCH_FAILED)),
                }
            })
            .map_err(|_| LAUNCH_FAILED)?;
        Ok(Self(job))
    }

    pub fn running(&self) -> bool {
        self.0
            .lock()
            .map_or(true, |job| job.phase == Phase::Running)
    }

    pub fn retry_blocked(&self) -> MaintenanceResult<bool> {
        self.0.lock().map(|job| job.code == Some(INSTALL_SHUTDOWN_UNCONFIRMED))
            .map_err(|_| OBSERVATION_FAILED.into())
    }

    pub fn view(&self) -> MaintenanceResult<UpdateJobView> {
        self.0
            .lock()
            .map(|job| job.view())
            .map_err(|_| OBSERVATION_FAILED.into())
    }
}

fn read_pipe(mut pipe: impl Read, state: &Mutex<JobState>) -> io::Result<()> {
    let mut buffer = [0; 4096];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(size) => {
                if let Ok(mut state) = state.lock() {
                    state.append(&buffer[..size]);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn observe(mut child: Child, state: Arc<Mutex<JobState>>) {
    let (sender, ended) = mpsc::channel();
    let drain = |pipe: Box<dyn Read + Send>| {
        let sender = sender.clone();
        let state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("dependency-output".into())
            .spawn(move || {
                let _ = sender.send(read_pipe(pipe, &state).is_ok());
            })
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    if drain(Box::new(stdout)).is_err() || drain(Box::new(stderr)).is_err() {
        let _ = child.kill();
        // The helper started, but its subtree's status is no longer observable.
        finish(&state, None, true, Some(INSTALL_SHUTDOWN_UNCONFIRMED));
        return;
    }
    drop(sender);
    let exit = child.wait();
    let deadline = Instant::now() + DRAIN_GRACE;
    let complete = (0..2).fold(true, |complete, _| {
        ended
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or(false)
            && complete
    });
    match exit {
        Ok(status) => finish(
            &state,
            status.code(),
            !complete,
            preparation_failure(status.code()),
        ),
        Err(_) => finish(&state, None, !complete, Some(INSTALL_SHUTDOWN_UNCONFIRMED)),
    }
}

fn preparation_failure(exit_code: Option<i32>) -> Option<&'static str> {
    match exit_code {
        Some(0) => None,
        Some(2) => Some("maintenance.dependencies.install_failed"),
        Some(INSTALL_TIMEOUT_EXIT) => Some(INSTALL_TIMEOUT),
        // The explicit unknown code and unexpected helper exits are both unsafe
        // to retry in this session. Neither can prove tree teardown.
        _ => Some(INSTALL_SHUTDOWN_UNCONFIRMED),
    }
}

fn finish(
    state: &Mutex<JobState>,
    exit_code: Option<i32>,
    output_incomplete: bool,
    code: Option<&'static str>,
) {
    if let Ok(mut state) = state.lock() {
        state.phase = if code.is_some() {
            Phase::Failed
        } else {
            Phase::Succeeded
        };
        state.exit_code = exit_code;
        state.output_incomplete = output_incomplete;
        state.code = code;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_retains_only_a_bounded_plain_text_tail() {
        let mut state = JobState::default();
        state.append(&vec![b'a'; MAX_TAIL * 2]);
        state.append(b"\nlast line\x1b\x07\n");
        let view = state.view();
        assert!(view.output_truncated && view.output.len() <= MAX_TAIL);
        assert!(view.output.ends_with("\nlast line\n"));
        assert_eq!(state.tail.len(), MAX_TAIL);
        state.append(&vec![0xff; MAX_TAIL]);
        assert!(state.view().output.len() <= MAX_TAIL);
    }

    #[test]
    fn only_confirmed_install_failures_are_retryable() {
        use super::super::{preparation_error_exit_code, INSTALL_SHUTDOWN_UNCONFIRMED_EXIT};

        for (exit, code, blocked) in [
            (Some(0), None, false),
            (Some(2), Some("maintenance.dependencies.install_failed"), false),
            (Some(preparation_error_exit_code(INSTALL_TIMEOUT)), Some(INSTALL_TIMEOUT), false),
            (Some(INSTALL_SHUTDOWN_UNCONFIRMED_EXIT), Some(INSTALL_SHUTDOWN_UNCONFIRMED), true),
            (Some(3), Some(INSTALL_SHUTDOWN_UNCONFIRMED), true),
            (None, Some(INSTALL_SHUTDOWN_UNCONFIRMED), true),
        ] {
            assert_eq!(preparation_failure(exit), code);
            let job = UpdateJob(Arc::new(Mutex::new(JobState::default())));
            finish(&job.0, exit, false, code);
            assert!(!job.running());
            assert_eq!(job.retry_blocked().unwrap(), blocked);
        }
        assert_eq!(preparation_error_exit_code(INSTALL_SHUTDOWN_UNCONFIRMED), INSTALL_SHUTDOWN_UNCONFIRMED_EXIT);
    }

    #[cfg(windows)]
    #[test]
    fn independent_child_drains_both_streams_and_reports_real_failure_then_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::process::CommandExt;
        let run = |exit| {
            let executable = std::env::var_os("ComSpec").unwrap();
            let pinned = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&executable)
                .unwrap();
            let mut command = Command::new(executable);
            command.args(["/D", "/C"]).raw_arg(match exit {
                2 => "echo stdout&echo stderr 1>&2&exit /b 2",
                22 => "echo shutdown could not be observed&exit /b 22",
                _ => "echo retry&exit /b 0",
            });
            let job = UpdateJob::spawn(command, pinned).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while job.running() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            (job.view().unwrap(), job.retry_blocked().unwrap())
        };
        let (failed, blocked) = run(2);
        assert!(!blocked);
        assert_eq!(failed.phase, Phase::Failed);
        assert_eq!(failed.exit_code, Some(2));
        assert!(!failed.output_incomplete);
        assert!(failed.output.contains("stdout") && failed.output.contains("stderr"));
        let (passed, blocked) = run(0);
        assert!(!blocked);
        assert_eq!(passed.phase, Phase::Succeeded);
        assert_eq!(passed.exit_code, Some(0));
        assert!(passed.output.contains("retry") && !passed.output.contains("stderr"));
        // The real observer receives an exit code. It must not infer a safe
        // retry from a terminal helper or parse arbitrary child output as policy.
        let (unknown, blocked) = run(22);
        assert_eq!(unknown.phase, Phase::Failed);
        assert_eq!(unknown.exit_code, Some(22));
        assert_eq!(unknown.code, Some(INSTALL_SHUTDOWN_UNCONFIRMED));
        assert!(blocked);
        assert!(unknown.output.contains("shutdown could not be observed"));
    }
}
