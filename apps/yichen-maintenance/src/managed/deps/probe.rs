//! Bounded observation of the sealed dependency worker, not an install deadline.
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::{PackageVersion, download};
use crate::MaintenanceResult;

pub(super) const BUDGET: Duration = Duration::from_secs(20 * 60);
const SLOW_AFTER: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(50);
const MAX_OUTPUT: usize = 64 * 1024;
const TIMEOUT: &str = "maintenance.dependencies.probe_timeout";
const FAILED: &str = "maintenance.dependencies.probe_failed";
const INVALID_OUTPUT: &str = "maintenance.dependencies.probe_output_invalid";
const OUTPUT_LIMIT: &str = "maintenance.dependencies.probe_output_limit";
const PROGRAM_INVALID: &str = "maintenance.dependencies.program_resources_invalid";

// The worker emits entry into each real phase, not timer heartbeats. Keep the
// allowlist ordered: only moving to the next phase confirms the previous one.
const STAGES: &[&str] = &[
    "program_resources",
    "locked_packages",
    "module_presence",
    "import_numpy",
    "import_torch",
    "import_torchaudio",
    "import_onnx",
    "import_onnxruntime",
    "import_soundfile",
    "binary_checks",
    "text_resources",
];
const COMPONENTS: &[&str] = &[
    "sovits-program",
    "nltk-data",
    "numpy",
    "torch",
    "torchaudio",
    "onnx",
    "onnxruntime",
    "transformers",
    "librosa",
    "fast-langdetect",
    "pytorch-lightning",
    "soundfile",
    "g2p-en",
    "jieba-fast",
    "nltk",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    stage: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    ok: bool,
    // Value requires the field to exist, even when the valid value is null.
    error: serde_json::Value,
    missing: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    Stage(Stage),
    Receipt(Receipt),
}

fn read_output(output: impl Read, observed: &AtomicUsize) -> Result<Option<Receipt>, &'static str> {
    let mut reader = BufReader::new(output.take((MAX_OUTPUT + 1) as u64));
    let mut total = 0;
    let mut line = Vec::new();
    let mut stage_count = 0;
    let mut receipt = None;
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).map_err(|_| FAILED)?;
        if read == 0 {
            return Ok(receipt);
        }
        total += read;
        if total > MAX_OUTPUT {
            return Err(OUTPUT_LIMIT);
        }
        if receipt.is_some() {
            return Err(INVALID_OUTPUT);
        }
        match serde_json::from_slice(&line).map_err(|_| INVALID_OUTPUT)? {
            Message::Stage(stage) if STAGES.get(stage_count) == Some(&stage.stage.as_str()) => {
                stage_count += 1;
                observed.store(stage_count, Ordering::Release);
            }
            Message::Receipt(result) => receipt = Some(result),
            _ => return Err(INVALID_OUTPUT),
        }
    }
}

fn verified_result(
    code: Option<i32>,
    receipt: Option<Receipt>,
    packages: &[PackageVersion],
) -> MaintenanceResult<bool> {
    let receipt = receipt.ok_or(if matches!(code, Some(0 | 12 | 13)) {
        INVALID_OUTPUT
    } else {
        FAILED
    })?;
    if code == Some(0) && receipt.ok && receipt.error.is_null() && receipt.missing.is_empty() {
        return Ok(true);
    }
    if receipt.ok
        || receipt.missing.is_empty()
        || receipt.missing.len() > 256
        || receipt
            .missing
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .len()
            != receipt.missing.len()
        || receipt.missing.iter().any(|name| {
            !COMPONENTS.contains(&name.as_str())
                && !packages.iter().any(|package| package.distribution == *name)
        })
    {
        return Err(INVALID_OUTPUT.into());
    }
    match (code, receipt.error.as_str()) {
        (Some(12), Some("runtime_dependency_missing")) => Ok(false),
        (Some(13), Some("runtime_program_invalid")) => Err(PROGRAM_INVALID.into()),
        _ => Err(INVALID_OUTPUT.into()),
    }
}

#[derive(Default)]
struct Progress {
    stage: usize,
    observed_at: Duration,
    slow_reported: bool,
    observed_child_exit: bool,
    output_read_complete: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Poll {
    Pending,
    Advanced,
    Slow,
    Deadline,
}

impl Progress {
    fn poll(&mut self, observed: usize, elapsed: Duration, budget: Duration) -> Poll {
        let advanced = observed > self.stage;
        if advanced {
            self.stage = observed;
            self.observed_at = elapsed;
            self.slow_reported = false;
        }
        if elapsed >= budget {
            Poll::Deadline
        } else if advanced {
            Poll::Advanced
        } else if !self.slow_reported && elapsed.saturating_sub(self.observed_at) >= SLOW_AFTER {
            self.slow_reported = true;
            Poll::Slow
        } else {
            Poll::Pending
        }
    }

    fn stage(&self) -> &'static str {
        if self.stage == 0 {
            "worker_start"
        } else {
            STAGES[self.stage - 1]
        }
    }

    fn last_verified(&self) -> &'static str {
        if self.stage < 2 {
            "none"
        } else {
            STAGES[self.stage - 2]
        }
    }

    fn report(&self, event: &str, elapsed: Duration) {
        download::transfer_heading(format_args!(
            "SoVITS dependency probe: {event}; stage={}; last_verified={}; elapsed_ms={}; observed_child_exit={}; output_read_complete={}",
            self.stage(),
            self.last_verified(),
            elapsed.as_millis(),
            self.observed_child_exit,
            self.output_read_complete
        ));
    }
}

pub(super) fn run(
    command: &mut Command,
    packages: &[PackageVersion],
    budget: Duration,
) -> MaintenanceResult<bool> {
    let started = Instant::now();
    let mut progress = Progress::default();
    download::transfer_heading(format_args!(
        "\u{9a8c}\u{8bc1} SoVITS \u{4f9d}\u{8d56} / Verifying SoVITS dependencies; budget_seconds={}",
        budget.as_secs()
    ));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|_| {
        progress.report("worker_spawn_failed", started.elapsed());
        FAILED
    })?;
    #[cfg(windows)]
    let job = yichen_webview_native::KillOnCloseJob::assign(&child).ok();
    #[cfg(windows)]
    if job.is_none() {
        progress.report("owned_job_unavailable", started.elapsed());
    }
    let result = observe(&mut child, packages, started, budget, &mut progress);
    // Best-effort attachment cannot prove the venv launcher's already-started
    // descendants are in the job. Never join a reader that may await pipe EOF.
    #[cfg(windows)]
    drop(job);
    if result.is_err() && !stop_child(&mut child) {
        progress.report("worker_exit_unconfirmed", started.elapsed());
    }
    result
}

fn observe(
    child: &mut Child,
    packages: &[PackageVersion],
    started: Instant,
    budget: Duration,
    progress: &mut Progress,
) -> MaintenanceResult<bool> {
    let output = child.stdout.take().ok_or(FAILED)?;
    let (send, receive) = mpsc::sync_channel(1);
    let observed = Arc::new(AtomicUsize::new(0));
    let reader_observed = Arc::clone(&observed);
    std::thread::Builder::new()
        .name("sovits-dependency-probe".into())
        .spawn(move || {
            let _ = send.send(read_output(output, &reader_observed));
        })
        .map_err(|_| FAILED)?;
    let mut receipt = None;
    let mut exit = None;
    loop {
        let elapsed = started.elapsed();
        if exit.is_none() {
            exit = child.try_wait().map_err(|_| {
                progress.report("worker_wait_failed", elapsed);
                FAILED
            })?;
            progress.observed_child_exit = exit.is_some();
        }
        let mut output_error = None;
        if receipt.is_none() {
            match receive.try_recv() {
                Ok(Ok(result)) => {
                    receipt = Some(result);
                    progress.output_read_complete = true;
                }
                Ok(Err(error)) => output_error = Some(error),
                Err(mpsc::TryRecvError::Disconnected) => output_error = Some(FAILED),
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(error) = output_error {
            // In particular, stop a writer immediately if the reader reached
            // the cap; do not wait on a now-undrained pipe for the full budget.
            progress.report(error, elapsed);
            return Err(error.into());
        }
        match progress.poll(observed.load(Ordering::Acquire), elapsed, budget) {
            Poll::Advanced => progress.report("stage_observed", elapsed),
            Poll::Slow => progress.report(
                "still_verifying_no_new_stage_not_a_deadlock_diagnosis",
                elapsed,
            ),
            Poll::Deadline => {
                progress.report("deadline_exceeded_not_a_deadlock_diagnosis", elapsed);
                return Err(TIMEOUT.into());
            }
            Poll::Pending => {}
        }
        if let Some(status) = exit {
            if let Some(receipt) = receipt {
                let result = verified_result(status.code(), receipt, packages);
                progress.report(
                    match &result {
                        Ok(true) => "verified",
                        Ok(false) => "dependencies_unavailable",
                        Err(code) => code,
                    },
                    elapsed,
                );
                return result;
            }
        }
        std::thread::sleep(POLL.min(budget.saturating_sub(started.elapsed())));
    }
}

fn stop_child(child: &mut Child) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return true;
    }
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUCCESS: &str = "{\"ok\":true,\"error\":null,\"missing\":[]}";
    const MISSING: &str =
        "{\"ok\":false,\"error\":\"runtime_dependency_missing\",\"missing\":[\"torch\"]}";

    #[test]
    fn registration_requires_matching_bounded_receipt_and_exit() {
        let stage = AtomicUsize::new(0);
        let parse = |raw: &str| read_output(raw.as_bytes(), &stage).unwrap();
        assert!(verified_result(Some(0), parse(SUCCESS), &[]).unwrap());
        assert!(!verified_result(Some(12), parse(MISSING), &[]).unwrap());
        let program = MISSING
            .replace("runtime_dependency_missing", "runtime_program_invalid")
            .replace("torch", "nltk-data");
        assert_eq!(
            verified_result(Some(13), parse(&program), &[]).unwrap_err(),
            PROGRAM_INVALID
        );
        assert_eq!(
            verified_result(Some(0), parse(""), &[]).unwrap_err(),
            INVALID_OUTPUT
        );
        assert_eq!(
            verified_result(Some(0), parse(MISSING), &[]).unwrap_err(),
            INVALID_OUTPUT
        );
        assert_eq!(
            verified_result(
                Some(12),
                parse(&MISSING.replace("torch", "C:/private/path")),
                &[]
            )
            .unwrap_err(),
            INVALID_OUTPUT
        );
    }

    #[test]
    fn progress_is_ordered_and_never_a_terminal_receipt() {
        let stage = AtomicUsize::new(0);
        let first = "{\"stage\":\"program_resources\"}\n";
        assert!(read_output(first.as_bytes(), &stage).unwrap().is_none());
        assert_eq!(stage.load(Ordering::Acquire), 1);
        for invalid in [
            format!("{first}{first}"),
            "{\"stage\":\"import_torch\"}".into(),
            "{\"stage\":\"C:/private\"}".into(),
            format!("{SUCCESS}\n{first}"),
            format!("{SUCCESS}\n{SUCCESS}"),
            "{\"ok\":true,\"missing\":[]}".into(),
            "{\"ok\":true,\"ok\":true,\"error\":null,\"missing\":[]}".into(),
        ] {
            assert_eq!(
                read_output(invalid.as_bytes(), &stage).err(),
                Some(INVALID_OUTPUT)
            );
        }
        let over = vec![b'x'; MAX_OUTPUT + 1];
        assert_eq!(
            read_output(over.as_slice(), &stage).err(),
            Some(OUTPUT_LIMIT)
        );
    }

    #[test]
    fn slow_phase_is_not_a_deadline_and_advances_never_extend_the_wall_budget() {
        let mut state = Progress::default();
        let seconds = Duration::from_secs;
        assert_eq!(state.poll(0, seconds(45), BUDGET), Poll::Slow);
        assert_eq!(state.last_verified(), "none");
        assert_eq!(state.poll(0, seconds(480), BUDGET), Poll::Pending);
        assert_eq!(state.poll(1, seconds(500), BUDGET), Poll::Advanced);
        assert_eq!(state.poll(1, seconds(545), BUDGET), Poll::Slow);
        assert_eq!(state.poll(2, seconds(1199), BUDGET), Poll::Advanced);
        assert_eq!(state.last_verified(), "program_resources");
        assert_eq!(state.poll(3, BUDGET, BUDGET), Poll::Deadline);
    }

    #[cfg(windows)]
    #[test]
    fn supervisor_validates_process_output_and_ends_a_blocked_writer_or_timeout() {
        let powershell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let run_fixture = |script: &str, seconds: u64| {
            let mut command = Command::new(&powershell);
            command.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ]);
            run(&mut command, &[], Duration::from_secs(seconds))
        };
        let good = format!(
            "[Console]::WriteLine('{{\"stage\":\"program_resources\"}}'); [Console]::WriteLine('{SUCCESS}'); exit 0"
        );
        assert!(run_fixture(&good, 5).unwrap());
        assert_eq!(run_fixture("exit 0", 5).unwrap_err(), INVALID_OUTPUT);
        assert_eq!(
            run_fixture("[Console]::Write('x' * 196608); Start-Sleep -Seconds 8", 5).unwrap_err(),
            OUTPUT_LIMIT
        );
        assert_eq!(
            run_fixture("Start-Sleep -Seconds 8", 1).unwrap_err(),
            TIMEOUT
        );
    }
}
