use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::beichen::DesktopBeichenState;
use crate::ipc;

const VISION_UTILITY_SWITCH: &str = "--vision-control-utility";
const STDERR_MAX_BYTES: u64 = 65_536;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const CANCELLATION_GRACE: Duration = Duration::from_millis(500);
static OUTPUT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const MAX_CAPTURE_TIMING_MS: f64 = 300_000.0;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureTiming {
    r#type: String,
    capture_ms: f64,
    encoding_ms: f64,
    worker_local_ms: f64,
}

fn parse_capture_timing(stderr: &[u8]) -> Option<CaptureTiming> {
    let mut found = None;
    for line in stderr.split(|byte| *byte == b'\n') {
        let Ok(timing) = serde_json::from_slice::<CaptureTiming>(line) else {
            continue;
        };
        if timing.r#type != "vision_control.capture_timing"
            || [
                timing.capture_ms,
                timing.encoding_ms,
                timing.worker_local_ms,
            ]
            .iter()
            .any(|value| !value.is_finite() || !(0.0..=MAX_CAPTURE_TIMING_MS).contains(value))
        {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(timing);
    }
    found
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VisionUtilityError {
    PlatformUnsupported,
    RuntimeUnavailable,
    SpawnFailed,
    TimedOut,
    OutputTooLarge,
    OutputUnavailable,
    Cancelled,
}

pub(crate) struct VisionUtilityOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum ConversationPngCaptureError {
    CacheUnavailable,
    NonceUnavailable(&'static str),
    Utility(VisionUtilityError),
    UtilityExit(ExitStatus),
    PngUnavailable,
}

#[derive(Debug)]
pub(crate) struct ConversationPngCapture {
    pub png_bytes: Vec<u8>,
    pub metadata_json: Vec<u8>,
}

pub(crate) fn capture_conversation_png(
    beichen: &DesktopBeichenState,
    person_id: &str,
    resolution: &str,
    target_kind: &str,
    target_id: Option<&str>,
) -> Result<ConversationPngCapture, ConversationPngCaptureError> {
    let sidecar_root = beichen
        .data_root()
        .directory(yichen_runtime::DataDirectory::BeichenSidecar);
    capture_conversation_png_with(
        &sidecar_root,
        person_id,
        resolution,
        target_kind,
        target_id,
        |arguments| {
            run(
                beichen,
                "quick-capture",
                arguments,
                Duration::from_secs(20),
                4_096,
            )
        },
    )
}

fn capture_conversation_png_with(
    sidecar_root: &Path,
    person_id: &str,
    resolution: &str,
    target_kind: &str,
    target_id: Option<&str>,
    run_capture: impl FnOnce(Vec<OsString>) -> Result<VisionUtilityOutput, VisionUtilityError>,
) -> Result<ConversationPngCapture, ConversationPngCaptureError> {
    let person_scope = format!("{:x}", Sha256::digest(person_id.as_bytes()));
    let capture_dir = sidecar_root
        .join("runtime_state")
        .join("vision-control")
        .join("staging")
        .join(&person_scope[..32]);
    fs::create_dir_all(&capture_dir).map_err(|_| ConversationPngCaptureError::CacheUnavailable)?;
    let nonce = ipc::random_hex(10).map_err(ConversationPngCaptureError::NonceUnavailable)?;
    let capture_path = capture_dir.join(format!("conversation-staging-{nonce}.png"));
    let mut arguments = vec![
        OsString::from("--output"),
        capture_path.as_os_str().to_owned(),
        OsString::from("--resolution"),
        OsString::from(resolution),
        OsString::from("--target-kind"),
        OsString::from(target_kind),
        OsString::from("--metadata-json"),
    ];
    if let Some(target_id) = target_id {
        arguments.extend([OsString::from("--target-id"), OsString::from(target_id)]);
    }
    let result = run_capture(arguments)
        .map_err(ConversationPngCaptureError::Utility)
        .and_then(|output| {
            if !output.status.success() {
                return Err(ConversationPngCaptureError::UtilityExit(output.status));
            }
            let png_bytes =
                fs::read(&capture_path).map_err(|_| ConversationPngCaptureError::PngUnavailable)?;
            Ok(ConversationPngCapture {
                png_bytes,
                metadata_json: output.stdout,
            })
        });
    let _ = fs::remove_file(&capture_path);
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XingshiNotebookRestoreMode {
    Empty,
    Replace,
}

impl XingshiNotebookRestoreMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Replace => "replace",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct XingshiNotebookRestoreRequest<'a> {
    person_id: &'a str,
    workspace_id: &'a str,
    restore_id: &'a str,
    mode: XingshiNotebookRestoreMode,
    expected_chain_sha256: &'a str,
    postgres_restore_receipt_sha256: &'a str,
    legacy_postgres_restore_receipt_sha256: Option<&'a str>,
}

impl<'a> XingshiNotebookRestoreRequest<'a> {
    pub(crate) const fn new(
        person_id: &'a str,
        workspace_id: &'a str,
        restore_id: &'a str,
        mode: XingshiNotebookRestoreMode,
        expected_chain_sha256: &'a str,
        postgres_restore_receipt_sha256: &'a str,
    ) -> Self {
        Self {
            person_id,
            workspace_id,
            restore_id,
            mode,
            expected_chain_sha256,
            postgres_restore_receipt_sha256,
            legacy_postgres_restore_receipt_sha256: None,
        }
    }

    pub(crate) const fn with_legacy_postgres_restore_receipt(mut self, digest: Option<&'a str>) -> Self {
        self.legacy_postgres_restore_receipt_sha256 = digest;
        self
    }
}

/// Runs the one-shot Notebook restore entry point without constructing the
/// normal sidecar protocol worker or injecting the vision utility switch.
/// Every argument is typed here so callers cannot smuggle arbitrary sidecar
/// command-line options across the offline recovery boundary.
pub(crate) fn run_xingshi_notebook_restore(
    beichen: &DesktopBeichenState,
    request: XingshiNotebookRestoreRequest<'_>,
    timeout: Duration,
    max_stdout_bytes: u64,
) -> Result<VisionUtilityOutput, VisionUtilityError> {
    if !cfg!(windows) {
        return Err(VisionUtilityError::PlatformUnsupported);
    }
    let (executable, resource_root, data_root) = beichen
        .offline_notebook_restore_roots(request.person_id)
        .map_err(|_| VisionUtilityError::RuntimeUnavailable)?;
    if !executable.is_file() || !resource_root.is_dir() || !data_root.is_dir() {
        return Err(VisionUtilityError::RuntimeUnavailable);
    }
    let arguments = xingshi_notebook_restore_arguments(&data_root, &resource_root, request);
    run_bounded_process(
        executable,
        &data_root,
        "xingshi-notebook-restore",
        arguments,
        timeout,
        max_stdout_bytes,
        None,
    )
}

fn xingshi_notebook_restore_arguments(
    data_root: &std::path::Path,
    resource_root: &std::path::Path,
    request: XingshiNotebookRestoreRequest<'_>,
) -> Vec<OsString> {
    let mut arguments = vec![
        OsString::from("--restore-xingshi-notebook"),
        OsString::from("--data-root"),
        data_root.as_os_str().to_os_string(),
        OsString::from("--resource-root"),
        resource_root.as_os_str().to_os_string(),
        OsString::from("--xingshi-notebook-workspace-id"),
        OsString::from(request.workspace_id),
        OsString::from("--xingshi-notebook-restore-id"),
        OsString::from(request.restore_id),
        OsString::from("--xingshi-notebook-restore-mode"),
        OsString::from(request.mode.as_str()),
        OsString::from("--xingshi-notebook-expected-chain-sha256"),
        OsString::from(request.expected_chain_sha256),
        OsString::from("--xingshi-postgres-restore-receipt-sha256"),
        OsString::from(request.postgres_restore_receipt_sha256),
    ];
    if let Some(digest) = request.legacy_postgres_restore_receipt_sha256 {
        arguments.extend([
            OsString::from("--xingshi-legacy-postgres-restore-receipt-sha256"),
            OsString::from(digest),
        ]);
    }
    arguments
}

pub(crate) fn run(
    beichen: &DesktopBeichenState,
    utility: &str,
    arguments: impl IntoIterator<Item = OsString>,
    timeout: Duration,
    max_stdout_bytes: u64,
) -> Result<VisionUtilityOutput, VisionUtilityError> {
    run_vision_utility(beichen, utility, arguments, timeout, max_stdout_bytes, None)
}

pub(crate) fn run_guarded(
    beichen: &DesktopBeichenState,
    utility: &str,
    arguments: impl IntoIterator<Item = OsString>,
    timeout: Duration,
    max_stdout_bytes: u64,
    guard: &dyn Fn() -> bool,
) -> Result<VisionUtilityOutput, VisionUtilityError> {
    run_vision_utility(
        beichen,
        utility,
        arguments,
        timeout,
        max_stdout_bytes,
        Some(guard),
    )
}

fn run_vision_utility(
    beichen: &DesktopBeichenState,
    utility: &str,
    arguments: impl IntoIterator<Item = OsString>,
    timeout: Duration,
    max_stdout_bytes: u64,
    guard: Option<&dyn Fn() -> bool>,
) -> Result<VisionUtilityOutput, VisionUtilityError> {
    if !cfg!(windows) {
        return Err(VisionUtilityError::PlatformUnsupported);
    }
    let (executable, resource_root, data_root) = beichen.vision_utility_roots();
    if !executable.is_file() || !resource_root.is_dir() || !data_root.is_dir() {
        return Err(VisionUtilityError::RuntimeUnavailable);
    }
    let arguments = std::iter::once(OsString::from(VISION_UTILITY_SWITCH))
        .chain(std::iter::once(OsString::from(utility)))
        .chain(std::iter::once(OsString::from("--data-root")))
        .chain(std::iter::once(data_root.as_os_str().to_os_string()))
        .chain(std::iter::once(OsString::from("--resource-root")))
        .chain(std::iter::once(resource_root.as_os_str().to_os_string()))
        .chain(arguments);
    run_bounded_process(
        executable,
        &data_root,
        "vision-control",
        arguments,
        timeout,
        max_stdout_bytes,
        guard,
    )
}

pub(crate) fn run_bounded_process(
    executable: std::path::PathBuf,
    data_root: &std::path::Path,
    operation: &str,
    arguments: impl IntoIterator<Item = OsString>,
    timeout: Duration,
    max_stdout_bytes: u64,
    guard: Option<&dyn Fn() -> bool>,
) -> Result<VisionUtilityOutput, VisionUtilityError> {
    if guard.is_some_and(|guard| !guard()) {
        return Err(VisionUtilityError::Cancelled);
    }
    let output_root = data_root
        .join("runtime_state")
        .join(operation)
        .join("utility-output");
    fs::create_dir_all(&output_root).map_err(|_| VisionUtilityError::OutputUnavailable)?;
    let nonce = format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        OUTPUT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    );
    let stdout_path = output_root.join(format!("{nonce}.stdout"));
    let stderr_path = output_root.join(format!("{nonce}.stderr"));
    let stdout_file =
        File::create(&stdout_path).map_err(|_| VisionUtilityError::OutputUnavailable)?;
    let stderr_file = match File::create(&stderr_path) {
        Ok(file) => file,
        Err(_) => {
            let _ = fs::remove_file(&stdout_path);
            return Err(VisionUtilityError::OutputUnavailable);
        }
    };
    let mut command = std::process::Command::new(executable);
    command
        .args(arguments)
        .stdin(if guard.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let process_started = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => {
            cleanup(&stdout_path, &stderr_path);
            return Err(VisionUtilityError::SpawnFailed);
        }
    };
    let deadline = Instant::now() + timeout;
    // EOF requests cooperative cancellation, allowing input cleanup to release
    // already pressed buttons/modifiers before the bounded kill fallback.
    let mut guard_stdin = child.stdin.take();
    let mut cancellation_deadline = None;
    let mut cancellation_error = VisionUtilityError::Cancelled;
    let status = loop {
        if cancellation_deadline.is_none() && guard.is_some_and(|guard| !guard()) {
            drop(guard_stdin.take());
            cancellation_deadline = Some(Instant::now() + CANCELLATION_GRACE);
        } else if cancellation_deadline.is_none() && guard.is_some() && Instant::now() >= deadline {
            drop(guard_stdin.take());
            cancellation_deadline = Some(Instant::now() + CANCELLATION_GRACE);
            cancellation_error = VisionUtilityError::TimedOut;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancellation_deadline.is_some_and(|until| Instant::now() >= until) => {
                let _ = child.kill();
                let _ = child.wait();
                cleanup(&stdout_path, &stderr_path);
                return Err(cancellation_error);
            }
            Ok(None) if cancellation_deadline.is_some() || Instant::now() < deadline => {
                std::thread::sleep(POLL_INTERVAL)
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                cleanup(&stdout_path, &stderr_path);
                return Err(VisionUtilityError::TimedOut);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                cleanup(&stdout_path, &stderr_path);
                return Err(VisionUtilityError::OutputUnavailable);
            }
        }
    };
    let utility_total_ms = process_started.elapsed().as_secs_f64() * 1000.0;
    let stdout_size = fs::metadata(&stdout_path)
        .map(|value| value.len())
        .unwrap_or(u64::MAX);
    let stderr_size = fs::metadata(&stderr_path)
        .map(|value| value.len())
        .unwrap_or(u64::MAX);
    if stdout_size > max_stdout_bytes || stderr_size > STDERR_MAX_BYTES {
        cleanup(&stdout_path, &stderr_path);
        return Err(VisionUtilityError::OutputTooLarge);
    }
    let mut stdout = Vec::with_capacity(stdout_size as usize);
    let read_result = File::open(&stdout_path).and_then(|mut file| file.read_to_end(&mut stdout));
    let timing = if operation == "vision-control" {
        fs::read(&stderr_path)
            .ok()
            .and_then(|stderr| parse_capture_timing(&stderr))
    } else {
        None
    };
    cleanup(&stdout_path, &stderr_path);
    read_result.map_err(|_| VisionUtilityError::OutputUnavailable)?;
    if let Some(timing) = timing.filter(|_| utility_total_ms <= MAX_CAPTURE_TIMING_MS) {
        eprintln!(
            "{}",
            serde_json::json!({
                "type": "vision_control.capture_timing",
                "utility_total_ms": utility_total_ms,
                "capture_ms": timing.capture_ms,
                "encoding_ms": timing.encoding_ms,
                "worker_local_ms": timing.worker_local_ms,
            })
        );
    }
    Ok(VisionUtilityOutput { status, stdout })
}

fn cleanup(stdout_path: &std::path::Path, stderr_path: &std::path::Path) {
    let _ = fs::remove_file(stdout_path);
    let _ = fs::remove_file(stderr_path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, unix))]
    fn capture_exit_status(code: u8) -> ExitStatus {
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(u32::from(code))
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw(i32::from(code) << 8)
        }
    }

    #[cfg(any(windows, unix))]
    fn capture_fixture(
        run_capture: impl FnOnce(&Path, &[OsString]) -> Result<VisionUtilityOutput, VisionUtilityError>,
    ) -> Result<ConversationPngCapture, ConversationPngCaptureError> {
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let root = parent.join(format!("yichen-vision-png-test-{}", ipc::random_hex(16).unwrap()));
        fs::create_dir(&root).unwrap();
        let mut staged = None;
        let result = capture_conversation_png_with(
            &root,
            "fixture-person",
            "1080p",
            "window",
            Some("fixture-window"),
            |arguments| {
                let path = Path::new(&arguments[1]);
                staged = Some(path.to_path_buf());
                run_capture(path, &arguments)
            },
        );
        let staged = staged.expect("utility called with its staging path");
        let scope = format!("{:x}", Sha256::digest(b"fixture-person"));
        let expected_dir = root
            .join("runtime_state")
            .join("vision-control")
            .join("staging")
            .join(&scope[..32]);
        let removed = !staged.try_exists().unwrap();
        let resolved = root.canonicalize().unwrap();
        assert_eq!(resolved.parent(), Some(parent.as_path()));
        assert_eq!(resolved.file_name(), root.file_name());
        fs::remove_dir_all(resolved).unwrap();
        assert_eq!(staged.parent(), Some(expected_dir.as_path()));
        assert!(
            staged
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .starts_with("conversation-staging-")
        );
        assert_eq!(staged.extension(), Some(std::ffi::OsStr::new("png")));
        assert!(removed, "staging must be cleared before returning the result");
        result
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn conversation_capture_returns_png_and_metadata_without_leaving_the_staged_file() {
        let result = capture_fixture(|path, arguments| {
            assert_eq!(arguments[0], "--output");
            assert_eq!(
                arguments[2..],
                [
                    "--resolution",
                    "1080p",
                    "--target-kind",
                    "window",
                    "--metadata-json",
                    "--target-id",
                    "fixture-window"
                ]
                .map(OsString::from)
            );
            fs::write(path, b"fixture-png").unwrap();
            Ok(VisionUtilityOutput {
                status: capture_exit_status(0),
                stdout: b"fixture-metadata".to_vec(),
            })
        })
        .unwrap();
        assert_eq!(result.png_bytes, b"fixture-png");
        assert_eq!(result.metadata_json, b"fixture-metadata");
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn conversation_capture_cleans_partial_png_on_utility_and_output_failures() {
        let timeout = capture_fixture(|path, _| {
            fs::write(path, b"partial").unwrap();
            Err(VisionUtilityError::TimedOut)
        });
        assert!(matches!(
            timeout,
            Err(ConversationPngCaptureError::Utility(
                VisionUtilityError::TimedOut
            ))
        ));

        let unavailable = capture_fixture(|path, _| {
            fs::write(path, b"partial").unwrap();
            Ok(VisionUtilityOutput {
                status: capture_exit_status(5),
                stdout: Vec::new(),
            })
        });
        assert!(
            matches!(unavailable, Err(ConversationPngCaptureError::UtilityExit(status)) if status.code() == Some(5))
        );

        let missing_png = capture_fixture(|_, _| {
            Ok(VisionUtilityOutput {
                status: capture_exit_status(0),
                stdout: Vec::new(),
            })
        });
        assert!(matches!(
            missing_png,
            Err(ConversationPngCaptureError::PngUnavailable)
        ));
    }

    #[test]
    fn capture_timing_accepts_only_bounded_numeric_record_without_private_fields() {
        let valid = serde_json::json!({
            "type": "vision_control.capture_timing",
            "capture_ms": 12.5,
            "encoding_ms": 4.25,
            "worker_local_ms": 18.0,
        });
        let parsed = parse_capture_timing(valid.to_string().as_bytes()).expect("valid timing");
        assert_eq!(parsed.capture_ms, 12.5);
        for (key, value) in [
            ("path", serde_json::json!("C:\\private\\capture.png")),
            ("native_handle", serde_json::json!(123)),
            ("capture_ms", serde_json::json!(-1)),
            ("encoding_ms", serde_json::json!(300_001)),
            ("worker_local_ms", serde_json::json!(true)),
            ("type", serde_json::json!("other")),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = value;
            assert!(parse_capture_timing(invalid.to_string().as_bytes()).is_none());
        }
        assert!(parse_capture_timing(b"{\"type\":\"vision_control.capture_timing\",\"capture_ms\":1e400,\"encoding_ms\":1,\"worker_local_ms\":2}").is_none());
        let duplicate = format!("{valid}\n{valid}");
        assert!(parse_capture_timing(duplicate.as_bytes()).is_none());
    }

    #[test]
    fn notebook_restore_uses_only_the_fixed_one_shot_argument_contract() {
        let chain = "a".repeat(64);
        let canonical = "b".repeat(64);
        let legacy = "c".repeat(64);
        let data_root = std::path::Path::new("C:\\profile");
        let resource_root = std::path::Path::new("C:\\resources");
        let request = XingshiNotebookRestoreRequest::new("person-test", "workspace-test", "restore-test",
            XingshiNotebookRestoreMode::Replace, &chain, &canonical);
        let arguments = xingshi_notebook_restore_arguments(
            data_root, resource_root, request,
        );
        let text = arguments
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(text[0], "--restore-xingshi-notebook");
        assert_eq!(text[10], "replace");
        assert!(!text.iter().any(|value| value == VISION_UTILITY_SWITCH));
        assert_eq!(text.len(), 15);
        let compatible = xingshi_notebook_restore_arguments(
            data_root, resource_root, request.with_legacy_postgres_restore_receipt(Some(&legacy)),
        );
        assert_eq!(&compatible[..arguments.len()], arguments.as_slice());
        assert_eq!(&compatible[arguments.len()..], &[
            OsString::from("--xingshi-legacy-postgres-restore-receipt-sha256"), OsString::from(legacy),
        ]);
    }
}
