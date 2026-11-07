//! Shared native document-material tools for trusted host-side callers.
//!
//! Probe, extraction, page rendering and copy verification use the existing
//! isolated `--material-worker` process: one JSON request in, one bounded JSON
//! response out. The packaged sidecar is only the executable carrier here;
//! this API does not submit Workbench tasks or invoke its Task/Control/OCR APIs.
//! It owns no resource classification, OCR execution, persistence or manifests.
//!
//! # Host Authorization Boundary
//!
//! This is a raw-path native implementation, not a component-facing API or a
//! path authorizer. Before calling it, the host caller must prove authorization
//! and resolve safe paths within the caller's existing ownership/grant boundary:
//! read access for input/copy/manifest paths, and write/overwrite access for the
//! rendered output path and its parent directories. The caller must also select
//! trusted worker-program and runtime-root paths, and validate returned material
//! against its own source identity before using it. These methods do not acquire
//! host grants, canonicalize or root-fence paths, enforce user/tenant ownership,
//! or make arbitrary frontend paths safe. Components and modules must continue
//! through their authorized standard-tool host adapters, never receive or pass
//! through this crate's raw-path interface directly.
//!
//! The legacy worker protocol and `resource.stage3.material.*` error codes are
//! retained for compatibility with existing callers and worker operations.
//! Their historical names do not assign ownership to Resource or Workbench.
//!
//! [`DocumentMaterialWorker::export_pdf_pages`] is an in-memory conversion API,
//! not a path grant. It accepts bounded PNG page images and returns a PDF copy;
//! the caller separately chooses any authorized save destination.

mod pdf;

pub use pdf::{
    DOCUMENT_PDF_MAX_INPUT_BYTES, DOCUMENT_PDF_MAX_OUTPUT_BYTES, DOCUMENT_PDF_MAX_PAGE_PIXELS,
    DOCUMENT_PDF_MAX_PAGE_POINTS, DOCUMENT_PDF_MAX_PAGES, DOCUMENT_PDF_MAX_TOTAL_PIXELS,
    DOCUMENT_PDF_TIMEOUT, DocumentPdfExport, DocumentPdfPageImage,
};

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MATERIAL_WORKER_PROTOCOL: &str = "yichen.llm-workbench-material-worker.v1";
pub const MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
pub const MATERIAL_WORKER_DEFAULT_MAX_OUTPUT_BYTES: u64 = 2 * 1024 * 1024;
pub const MATERIAL_WORKER_MAX_PAGES: u32 = 4_096;
pub const MATERIAL_WORKER_MAX_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentMaterialRoute {
    DirectText,
    ExtractDocument,
    OcrImage,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMaterialProbe {
    pub route: DocumentMaterialRoute,
    pub pages: u32,
    pub pdf_kind: Option<String>,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMaterialExtract {
    pub route: DocumentMaterialRoute,
    pub pdf_kind: Option<String>,
    pub pages: u32,
    pub text: String,
    pub line_count: u64,
    pub byte_length: u64,
    pub sha256: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMaterialRenderPage {
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMaterialVerify {
    pub ok: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentMaterialErrorKind {
    InvalidRequest,
    Unavailable,
    Unsupported,
    TimedOut,
    WorkerFailed,
    InvalidResponse,
    Integrity,
}

#[derive(Debug, Clone)]
pub struct DocumentMaterialError {
    kind: DocumentMaterialErrorKind,
    code: String,
    detail: String,
}

impl DocumentMaterialError {
    fn new(
        kind: DocumentMaterialErrorKind,
        code: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            code: code.into(),
            detail: detail.into(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> DocumentMaterialErrorKind {
        self.kind
    }

    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl std::fmt::Display for DocumentMaterialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Document material error [{}]: {}",
            self.code, self.detail
        )
    }
}

impl std::error::Error for DocumentMaterialError {}

/// Isolated document operations over paths already authorized by a host caller.
///
/// The caller retains the authorization and integrity obligations documented in
/// the crate's host authorization boundary; constructing a worker grants none.
pub struct DocumentMaterialWorker {
    program: PathBuf,
    ocr_runtime_root: PathBuf,
    poll_interval: Duration,
}

impl DocumentMaterialWorker {
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, ocr_runtime_root: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            ocr_runtime_root: ocr_runtime_root.into(),
            poll_interval: Duration::from_millis(20),
        }
    }

    fn exchange(&self, request: &Value, timeout: Duration) -> Result<Value, DocumentMaterialError> {
        self.exchange_controlled(request, timeout, &mut || Ok(()))
    }

    fn exchange_controlled(
        &self,
        request: &Value,
        timeout: Duration,
        control: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Value, DocumentMaterialError> {
        self.exchange_bounded_controlled(request, timeout, 128 * 1024, 4 * 1024 * 1024, control)
    }

    fn exchange_bounded_controlled(
        &self,
        request: &Value,
        timeout: Duration,
        max_request_bytes: usize,
        max_response_bytes: usize,
        control: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Value, DocumentMaterialError> {
        let request_bytes = serde_json::to_vec(request).map_err(|error| {
            DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidRequest,
                "resource.stage3.material.request_invalid",
                error.to_string(),
            )
        })?;
        if request_bytes.len() > max_request_bytes {
            return Err(DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidRequest,
                "resource.stage3.material.request_too_large",
                "material worker request exceeds the bounded envelope",
            ));
        }
        let mut command = Command::new(&self.program);
        command
            .arg("--material-worker")
            .arg("--ocr-runtime-root")
            .arg(&self.ocr_runtime_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_worker_window(&mut command);
        let mut child = command.spawn().map_err(|error| {
            DocumentMaterialError::new(
                DocumentMaterialErrorKind::Unavailable,
                "resource.stage3.material.worker_unavailable",
                error.to_string(),
            )
        })?;
        let deadline = Instant::now() + timeout;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(worker_failed("material worker pipes are unavailable"));
        };
        let (stdin_sender, stdin_receiver) = mpsc::sync_channel(1);
        let (stdout_sender, stdout_receiver) = mpsc::sync_channel(1);
        let (stderr_sender, stderr_receiver) = mpsc::sync_channel(1);
        // A large conversion must not block the control/deadline loop while
        // waiting for the child to consume stdin. Killing the child closes it.
        thread::spawn(move || {
            let result = stdin.write_all(&request_bytes);
            drop(stdin);
            let _ = stdin_sender.send(result);
        });
        thread::spawn(move || {
            let _ = stdout_sender.send(read_bounded(stdout, max_response_bytes));
        });
        thread::spawn(move || {
            let _ = stderr_sender.send(read_bounded(stderr, 64 * 1024));
        });

        let status = loop {
            if let Err(code) = control() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(DocumentMaterialError::new(
                    DocumentMaterialErrorKind::WorkerFailed,
                    code,
                    "material worker was interrupted by its durable control gate",
                ));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(self.poll_interval),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DocumentMaterialError::new(
                        DocumentMaterialErrorKind::TimedOut,
                        "resource.stage3.material.worker_timed_out",
                        "material worker exceeded its hard deadline",
                    ));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(worker_failed(error.to_string()));
                }
            }
        };
        let capture_wait = || {
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2))
        };
        stdin_receiver
            .recv_timeout(capture_wait())
            .map_err(|_| worker_failed("material worker stdin delivery did not finish"))?
            .map_err(|error| worker_failed(error.to_string()))?;
        let stdout = stdout_receiver
            .recv_timeout(capture_wait())
            .map_err(|_| worker_failed("material worker stdout capture did not finish"))??;
        let stderr = stderr_receiver
            .recv_timeout(capture_wait())
            .map_err(|_| worker_failed("material worker stderr capture did not finish"))??;
        if !status.success() {
            return Err(worker_failed(if stderr.is_empty() {
                format!(
                    "material worker exited with {}",
                    status.code().unwrap_or(-1)
                )
            } else {
                String::from_utf8_lossy(&stderr).into_owned()
            }));
        }
        let response: Value = serde_json::from_slice(&stdout).map_err(|error| {
            DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidResponse,
                "resource.stage3.material.response_invalid",
                error.to_string(),
            )
        })?;
        if response.get("ok").and_then(Value::as_bool) != Some(true) {
            let code = response
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("resource.stage3.material.worker_failed");
            let detail = response
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("material worker failed");
            return Err(worker_response_failure(code, detail));
        }
        Ok(response)
    }

    pub fn probe(
        &self,
        input_path: &Path,
        file_name: &str,
    ) -> Result<DocumentMaterialProbe, DocumentMaterialError> {
        let value = self.exchange(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "probe",
                "input_path": input_path.to_string_lossy(),
                "file_name": file_name,
                "max_input_bytes": MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES,
            }),
            MATERIAL_WORKER_MAX_TIMEOUT,
        )?;
        Ok(DocumentMaterialProbe {
            route: parse_route(value.get("route"))?,
            pages: parse_page_count(value.get("pages"))?,
            pdf_kind: optional_string(value.get("pdf_kind")),
            size_bytes: parse_u64(value.get("size_bytes"), "size_bytes")?,
            sha256: parse_sha256(value.get("sha256"))?,
        })
    }

    pub fn probe_controlled(
        &self,
        input_path: &Path,
        file_name: &str,
        mut control: impl FnMut() -> Result<(), String>,
    ) -> Result<DocumentMaterialProbe, DocumentMaterialError> {
        let value = self.exchange_controlled(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "probe",
                "input_path": input_path.to_string_lossy(),
                "file_name": file_name,
                "max_input_bytes": MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES,
            }),
            MATERIAL_WORKER_MAX_TIMEOUT,
            &mut control,
        )?;
        Ok(DocumentMaterialProbe {
            route: parse_route(value.get("route"))?,
            pages: parse_page_count(value.get("pages"))?,
            pdf_kind: optional_string(value.get("pdf_kind")),
            size_bytes: parse_u64(value.get("size_bytes"), "size_bytes")?,
            sha256: parse_sha256(value.get("sha256"))?,
        })
    }

    pub fn extract(
        &self,
        input_path: &Path,
        file_name: &str,
    ) -> Result<DocumentMaterialExtract, DocumentMaterialError> {
        let value = self.exchange(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "extract",
                "input_path": input_path.to_string_lossy(),
                "file_name": file_name,
                "max_input_bytes": MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES,
                "max_output_bytes": MATERIAL_WORKER_DEFAULT_MAX_OUTPUT_BYTES,
            }),
            MATERIAL_WORKER_MAX_TIMEOUT,
        )?;
        Ok(DocumentMaterialExtract {
            route: parse_route(value.get("route"))?,
            pdf_kind: optional_string(value.get("pdf_kind")),
            pages: parse_page_count(value.get("pages"))?,
            text: value
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            line_count: parse_u64(value.get("line_count"), "line_count")?,
            byte_length: parse_u64(value.get("byte_length"), "byte_length")?,
            sha256: parse_sha256(value.get("sha256"))?,
            warnings: parse_strings(value.get("warnings")),
        })
    }

    pub fn extract_controlled(
        &self,
        input_path: &Path,
        file_name: &str,
        mut control: impl FnMut() -> Result<(), String>,
    ) -> Result<DocumentMaterialExtract, DocumentMaterialError> {
        let value = self.exchange_controlled(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "extract",
                "input_path": input_path.to_string_lossy(),
                "file_name": file_name,
                "max_input_bytes": MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES,
                "max_output_bytes": MATERIAL_WORKER_DEFAULT_MAX_OUTPUT_BYTES,
            }),
            MATERIAL_WORKER_MAX_TIMEOUT,
            &mut control,
        )?;
        Ok(DocumentMaterialExtract {
            route: parse_route(value.get("route"))?,
            pdf_kind: optional_string(value.get("pdf_kind")),
            pages: parse_page_count(value.get("pages"))?,
            text: value
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            line_count: parse_u64(value.get("line_count"), "line_count")?,
            byte_length: parse_u64(value.get("byte_length"), "byte_length")?,
            sha256: parse_sha256(value.get("sha256"))?,
            warnings: parse_strings(value.get("warnings")),
        })
    }

    pub fn render_page(
        &self,
        input_path: &Path,
        file_name: &str,
        page_index: u32,
        output_path: &Path,
    ) -> Result<DocumentMaterialRenderPage, DocumentMaterialError> {
        if page_index >= MATERIAL_WORKER_MAX_PAGES {
            return Err(DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidRequest,
                "resource.stage3.material.page_index_invalid",
                "page index exceeds the bounded page limit",
            ));
        }
        let value = self.exchange(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "render_page",
                "input_path": input_path.to_string_lossy(),
                "file_name": file_name,
                "page_index": page_index,
                "output_path": output_path.to_string_lossy(),
                "max_input_bytes": MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES,
            }),
            MATERIAL_WORKER_MAX_TIMEOUT,
        )?;
        parse_render_page(&value)
    }

    pub fn render_page_controlled(
        &self,
        input_path: &Path,
        file_name: &str,
        page_index: u32,
        output_path: &Path,
        mut control: impl FnMut() -> Result<(), String>,
    ) -> Result<DocumentMaterialRenderPage, DocumentMaterialError> {
        if page_index >= MATERIAL_WORKER_MAX_PAGES {
            return Err(DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidRequest,
                "resource.stage3.material.page_index_invalid",
                "page index exceeds the bounded page limit",
            ));
        }
        let value = self.exchange_controlled(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "render_page",
                "input_path": input_path.to_string_lossy(),
                "file_name": file_name,
                "page_index": page_index,
                "output_path": output_path.to_string_lossy(),
                "max_input_bytes": MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES,
            }),
            MATERIAL_WORKER_MAX_TIMEOUT,
            &mut control,
        )?;
        parse_render_page(&value)
    }

    pub fn verify_copy(
        &self,
        copy_path: &Path,
        manifest_path: &Path,
        expected_sha256: &str,
        expected_pages: u32,
    ) -> Result<DocumentMaterialVerify, DocumentMaterialError> {
        let value = self.exchange(
            &json!({
                "protocol": MATERIAL_WORKER_PROTOCOL,
                "operation": "verify_copy",
                "copy_path": copy_path.to_string_lossy(),
                "manifest_path": manifest_path.to_string_lossy(),
                "expected_sha256": expected_sha256,
                "expected_pages": expected_pages,
            }),
            Duration::from_secs(60),
        )?;
        Ok(DocumentMaterialVerify {
            ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
            reasons: parse_strings(value.get("reasons")),
        })
    }
}

fn hide_worker_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn read_bounded(mut reader: impl Read, limit: usize) -> Result<Vec<u8>, DocumentMaterialError> {
    let mut output = Vec::new();
    reader
        .by_ref()
        .take((limit + 1) as u64)
        .read_to_end(&mut output)
        .map_err(|error| worker_failed(error.to_string()))?;
    if output.len() > limit {
        return Err(worker_failed("worker output exceeded the bounded envelope"));
    }
    Ok(output)
}

fn worker_failed(detail: impl Into<String>) -> DocumentMaterialError {
    DocumentMaterialError::new(
        DocumentMaterialErrorKind::WorkerFailed,
        "resource.stage3.material.worker_failed",
        detail,
    )
}

fn worker_response_failure(code: &str, detail: &str) -> DocumentMaterialError {
    if let Some(error) = pdf::worker_response_failure(code, detail) {
        return error;
    }
    if code == "llm.workbench.material.page_limit_exceeded" {
        return DocumentMaterialError::new(
            DocumentMaterialErrorKind::Unsupported,
            "resource.stage3.material.page_limit_exceeded",
            detail,
        );
    }
    worker_failed(format!("{code}: {detail}"))
}

fn parse_route(value: Option<&Value>) -> Result<DocumentMaterialRoute, DocumentMaterialError> {
    match value.and_then(Value::as_str) {
        Some("direct_text") => Ok(DocumentMaterialRoute::DirectText),
        Some("extract_document") => Ok(DocumentMaterialRoute::ExtractDocument),
        Some("ocr_image") => Ok(DocumentMaterialRoute::OcrImage),
        Some("unsupported") => Ok(DocumentMaterialRoute::Unsupported),
        _ => Err(DocumentMaterialError::new(
            DocumentMaterialErrorKind::InvalidResponse,
            "resource.stage3.material.response_invalid",
            "material worker returned an invalid route",
        )),
    }
}

fn parse_u32(value: Option<&Value>, field: &str) -> Result<u32, DocumentMaterialError> {
    value
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidResponse,
                "resource.stage3.material.response_invalid",
                format!("material worker omitted {field}"),
            )
        })
}

fn parse_page_count(value: Option<&Value>) -> Result<u32, DocumentMaterialError> {
    let pages = parse_u32(value, "pages")?;
    if pages == 0 {
        return Err(DocumentMaterialError::new(
            DocumentMaterialErrorKind::InvalidResponse,
            "resource.stage3.material.response_invalid",
            "material worker returned an empty page range",
        ));
    }
    if pages > MATERIAL_WORKER_MAX_PAGES {
        return Err(DocumentMaterialError::new(
            DocumentMaterialErrorKind::InvalidResponse,
            "resource.stage3.material.page_limit_exceeded",
            format!(
                "material has {pages} pages but the supported limit is {MATERIAL_WORKER_MAX_PAGES}"
            ),
        ));
    }
    Ok(pages)
}

fn parse_u64(value: Option<&Value>, field: &str) -> Result<u64, DocumentMaterialError> {
    value.and_then(Value::as_u64).ok_or_else(|| {
        DocumentMaterialError::new(
            DocumentMaterialErrorKind::InvalidResponse,
            "resource.stage3.material.response_invalid",
            format!("material worker omitted {field}"),
        )
    })
}

fn parse_sha256(value: Option<&Value>) -> Result<String, DocumentMaterialError> {
    let value = value
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DocumentMaterialError::new(
                DocumentMaterialErrorKind::InvalidResponse,
                "resource.stage3.material.response_invalid",
                "material worker omitted sha256",
            )
        })?
        .to_owned();
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(DocumentMaterialError::new(
            DocumentMaterialErrorKind::InvalidResponse,
            "resource.stage3.material.response_invalid",
            "material worker returned an invalid sha256",
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn parse_render_page(value: &Value) -> Result<DocumentMaterialRenderPage, DocumentMaterialError> {
    let width = parse_u32(value.get("width"), "width")?;
    let height = parse_u32(value.get("height"), "height")?;
    let size_bytes = parse_u64(value.get("size_bytes"), "size_bytes")?;
    if width == 0
        || height == 0
        || size_bytes == 0
        || size_bytes > MATERIAL_WORKER_DEFAULT_MAX_INPUT_BYTES
    {
        return Err(DocumentMaterialError::new(
            DocumentMaterialErrorKind::InvalidResponse,
            "resource.stage3.material.response_invalid",
            "material worker returned invalid rendered-page dimensions or size",
        ));
    }
    Ok(DocumentMaterialRenderPage {
        width,
        height,
        size_bytes,
        sha256: parse_sha256(value.get("sha256"))?,
    })
}

fn optional_string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

fn parse_strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_material_worker_is_spawned_without_a_windows_console() {
        let source = include_str!("lib.rs");
        let exchange = source
            .split("fn exchange_controlled")
            .nth(1)
            .expect("material exchange")
            .split("pub fn probe")
            .next()
            .expect("exchange boundary");
        assert!(exchange.contains("hide_worker_window(&mut command)"));
        assert!(source.contains("command.creation_flags(CREATE_NO_WINDOW)"));
        assert!(exchange.contains("if let Err(code) = control()"));
        assert!(exchange.contains("child.kill()"));
        assert!(exchange.contains("child.wait()"));
    }

    #[test]
    fn route_parse_accepts_all_worker_values() {
        for (raw, expected) in [
            ("direct_text", DocumentMaterialRoute::DirectText),
            ("extract_document", DocumentMaterialRoute::ExtractDocument),
            ("ocr_image", DocumentMaterialRoute::OcrImage),
            ("unsupported", DocumentMaterialRoute::Unsupported),
        ] {
            assert_eq!(
                parse_route(Some(&json!(raw))).expect("route parses"),
                expected
            );
        }
        assert!(parse_route(Some(&json!("unknown"))).is_err());
        assert!(parse_route(None).is_err());
    }

    #[test]
    fn bounded_page_count_rejects_empty_and_silent_truncation() {
        assert_eq!(parse_page_count(Some(&json!(1))).expect("one page"), 1);
        let empty = parse_page_count(Some(&json!(0))).expect_err("empty page range");
        assert_eq!(empty.code(), "resource.stage3.material.response_invalid");
        let overflow =
            parse_page_count(Some(&json!(MATERIAL_WORKER_MAX_PAGES + 1))).expect_err("page limit");
        assert_eq!(
            overflow.code(),
            "resource.stage3.material.page_limit_exceeded"
        );
    }

    #[test]
    fn render_receipt_requires_nonzero_bounded_dimensions_and_size() {
        let valid = parse_render_page(&json!({
            "width": 10,
            "height": 20,
            "size_bytes": 30,
            "sha256": "A".repeat(64),
        }))
        .expect("valid render receipt");
        assert_eq!(valid.sha256, "a".repeat(64));
        assert!(
            parse_render_page(&json!({
                "width": 0,
                "height": 20,
                "size_bytes": 30,
                "sha256": "a".repeat(64),
            }))
            .is_err()
        );
    }

    #[test]
    fn page_limit_worker_failure_keeps_a_stable_public_code() {
        let error = worker_response_failure(
            "llm.workbench.material.page_limit_exceeded",
            "too many pages",
        );
        assert_eq!(error.code(), "resource.stage3.material.page_limit_exceeded");
        assert_eq!(error.kind(), DocumentMaterialErrorKind::Unsupported);
    }
}
