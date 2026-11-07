//! Isolated Stage 3 OCR experiments.
//!
//! OCR is intentionally not part of the Stage 3 text ingestion path. This
//! module can only return capability snapshots and ephemeral experiment
//! results; it has no candidate, review or corpus persistence port.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID, LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID,
    LlmWorkbenchOcrAvailability, LlmWorkbenchOcrCatalogRequest, LlmWorkbenchOcrCatalogSnapshot,
    LlmWorkbenchOcrDevice, LlmWorkbenchOcrExecutionKind, LlmWorkbenchOcrExecutionResult,
    LlmWorkbenchOcrModelKind, LlmWorkbenchOcrTaskCancelRequest, LlmWorkbenchOcrTaskReference,
    LlmWorkbenchOcrTaskSnapshot, LlmWorkbenchOcrTaskStartRequest, LlmWorkbenchOcrTaskState,
    ResourceStage3OcrAvailability, ResourceStage3OcrCapability,
    ResourceStage3OcrCapabilitySnapshot, ResourceStage3OcrDevice, ResourceStage3OcrEngineKind,
    ResourceStage3OcrPage, ResourceStage3OcrPoint, ResourceStage3OcrRegion,
    ResourceStage3OcrResult, TraceContext,
};
use yichen_llm_toolbox::LlmWorkbenchOcrPort;

pub const STAGE3_PP_OCRV5_MOBILE_CPU_ENGINE_ID: &str = "pp-ocrv5-mobile-cpu";
pub const STAGE3_DEEPSEEK_OCR_NVIDIA_GPU_ENGINE_ID: &str = "deepseek-ocr-nvidia-gpu";
pub const STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
pub const STAGE3_OCR_DEFAULT_MAX_OUTPUT_BYTES: u64 = 32 * 1024 * 1024;
pub const STAGE3_OCR_DEFAULT_MAX_RSS_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const STAGE3_OCR_MAX_TIMEOUT: Duration = Duration::from_secs(30 * 60);

const SUPPORTED_IMAGE_EXTENSIONS: &[&str] = &["bmp", "jpeg", "jpg", "png", "tif", "tiff", "webp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage3OcrExperimentEngine {
    PpOcrV5MobileCpu,
    DeepSeekOcrGpu,
}

impl Stage3OcrExperimentEngine {
    #[must_use]
    pub const fn engine_id(self) -> &'static str {
        match self {
            Self::PpOcrV5MobileCpu => STAGE3_PP_OCRV5_MOBILE_CPU_ENGINE_ID,
            Self::DeepSeekOcrGpu => STAGE3_DEEPSEEK_OCR_NVIDIA_GPU_ENGINE_ID,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3OcrExperimentLimits {
    pub timeout: Duration,
    pub max_input_bytes: u64,
    pub max_output_bytes: u64,
    pub max_rss_bytes: u64,
}

impl Default for Stage3OcrExperimentLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            max_input_bytes: STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes: STAGE3_OCR_DEFAULT_MAX_OUTPUT_BYTES,
            max_rss_bytes: STAGE3_OCR_DEFAULT_MAX_RSS_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3OcrExperimentRequest {
    pub experiment_id: String,
    pub engine: Option<Stage3OcrExperimentEngine>,
    pub input_path: PathBuf,
    pub continuation_hint: Option<String>,
    pub limits: Stage3OcrExperimentLimits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stage3OcrWorkerInvocation {
    pub protocol: &'static str,
    pub operation: &'static str,
    pub engine: Option<Stage3OcrExperimentEngine>,
    pub experiment_id: String,
    pub input_path: PathBuf,
    pub source_sha256: String,
    pub config_sha256: String,
    pub continuation_hint: Option<String>,
    pub timeout_ms: u64,
    pub max_input_bytes: u64,
    pub max_output_bytes: u64,
    pub max_rss_bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3OcrHostExecution {
    pub result: ResourceStage3OcrResult,
    pub resource_limit_enforced: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3OcrExperimentErrorKind {
    InvalidRequest,
    Unavailable,
    Unsupported,
    TimedOut,
    ResourceLimit,
    WorkerFailed,
    InvalidResponse,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3OcrExperimentError {
    kind: Stage3OcrExperimentErrorKind,
    code: &'static str,
    detail: String,
}

impl Stage3OcrExperimentError {
    fn new(
        kind: Stage3OcrExperimentErrorKind,
        code: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            code,
            detail: detail.into(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Stage3OcrExperimentErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl std::fmt::Display for Stage3OcrExperimentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Stage 3 OCR error [{}]: {}",
            self.code, self.detail
        )
    }
}

impl std::error::Error for Stage3OcrExperimentError {}

/// Strongly typed host boundary for a local, sandboxed OCR worker.
///
/// Deliberately absent are any storage or publication methods. A desktop or
/// Workbench adapter may implement this port, but the service still validates
/// all capability and result contracts before returning them.
pub trait Stage3OcrHostPort: Send + Sync {
    /// Workbench hosts freeze and enforce their own model policy. Legacy test
    /// hosts keep using the invocation limits carried by this compatibility
    /// boundary.
    fn owns_execution_policy(&self) -> bool {
        false
    }

    fn probe(
        &self,
        engine: Stage3OcrExperimentEngine,
        checked_at_unix_ms: u64,
        limits: &Stage3OcrExperimentLimits,
    ) -> Result<ResourceStage3OcrCapability, Stage3OcrExperimentError>;

    fn execute(
        &self,
        invocation: &Stage3OcrWorkerInvocation,
    ) -> Result<Stage3OcrHostExecution, Stage3OcrExperimentError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3OcrCancellationState {
    Continue,
    Cancel,
    Pause,
    AuthorityLost,
}

/// Optional control boundary used by long-running OCR hosts. It is deliberately
/// read-only: the Workbench host remains the sole owner of OCR task cancellation.
pub trait Stage3OcrCancellationProbe: Send + Sync {
    fn cancellation_state(&self) -> Stage3OcrCancellationState;
}

/// Stage 3 adapter for the Workbench-owned OCR registry and runtime.
///
/// Stage 3 retains its source path and digest fences. The adapter only maps the
/// already-frozen invocation to the standard Workbench OCR port and maps the
/// validated result back to the Stage 3 experiment contract.
pub struct WorkbenchStage3OcrHost<P> {
    port: P,
    trace: TraceContext,
    catalog_cache: Mutex<Option<LlmWorkbenchOcrCatalogSnapshot>>,
    cancellation_probe: Option<Arc<dyn Stage3OcrCancellationProbe>>,
}

impl<P> WorkbenchStage3OcrHost<P> {
    #[must_use]
    pub fn new(port: P, trace: TraceContext) -> Self {
        Self {
            port,
            trace,
            catalog_cache: Mutex::new(None),
            cancellation_probe: None,
        }
    }

    #[must_use]
    pub fn with_cancellation_probe(mut self, probe: Arc<dyn Stage3OcrCancellationProbe>) -> Self {
        self.cancellation_probe = Some(probe);
        self
    }

    fn cancellation_error(&self) -> Option<Stage3OcrExperimentError> {
        let state = self
            .cancellation_probe
            .as_ref()
            .map_or(Stage3OcrCancellationState::Continue, |probe| {
                probe.cancellation_state()
            });
        match state {
            Stage3OcrCancellationState::Continue => None,
            Stage3OcrCancellationState::Cancel => Some(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::WorkerFailed,
                "resource.stage3.knowledge_cancelled",
                "Database indexing was cancelled while OCR was running",
            )),
            Stage3OcrCancellationState::Pause => Some(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::WorkerFailed,
                "resource.stage3.knowledge_paused",
                "Database indexing was paused while OCR was running",
            )),
            Stage3OcrCancellationState::AuthorityLost => Some(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::Integrity,
                "resource.stage3.knowledge_authority_lost",
                "Database indexing lost its durable claim while OCR was running",
            )),
        }
    }
}

impl<P: LlmWorkbenchOcrPort> WorkbenchStage3OcrHost<P> {
    fn catalog_at(
        &self,
        checked_at_unix_ms: u64,
    ) -> Result<LlmWorkbenchOcrCatalogSnapshot, Stage3OcrExperimentError> {
        let cached = self.catalog_cache.lock().map_err(|_| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::WorkerFailed,
                "resource.stage3.ocr.workbench_catalog_cache_unavailable",
                "Workbench OCR catalog cache is unavailable",
            )
        })?;
        if let Some(snapshot) = cached
            .as_ref()
            .filter(|snapshot| snapshot.checked_at_unix_ms == checked_at_unix_ms)
        {
            return Ok(snapshot.clone());
        }
        drop(cached);

        let request = LlmWorkbenchOcrCatalogRequest {
            checked_at_unix_ms: Some(checked_at_unix_ms),
        };
        let snapshot = self
            .port
            .ocr_catalog(&self.trace, &request)
            .map_err(|error| map_workbench_error(&error))?;
        snapshot.validate().map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidResponse,
                "resource.stage3.ocr.workbench_catalog_invalid",
                error.to_string(),
            )
        })?;
        *self.catalog_cache.lock().map_err(|_| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::WorkerFailed,
                "resource.stage3.ocr.workbench_catalog_cache_unavailable",
                "Workbench OCR catalog cache is unavailable",
            )
        })? = Some(snapshot.clone());
        Ok(snapshot)
    }
}

impl<P: LlmWorkbenchOcrPort> Stage3OcrHostPort for WorkbenchStage3OcrHost<P> {
    fn owns_execution_policy(&self) -> bool {
        true
    }

    fn probe(
        &self,
        engine: Stage3OcrExperimentEngine,
        checked_at_unix_ms: u64,
        _limits: &Stage3OcrExperimentLimits,
    ) -> Result<ResourceStage3OcrCapability, Stage3OcrExperimentError> {
        let snapshot = self.catalog_at(checked_at_unix_ms.max(1))?;
        map_workbench_capability(&snapshot, engine)
    }

    fn execute(
        &self,
        invocation: &Stage3OcrWorkerInvocation,
    ) -> Result<Stage3OcrHostExecution, Stage3OcrExperimentError> {
        if let Some(error) = self.cancellation_error() {
            return Err(error);
        }
        let input_path = invocation.input_path.to_str().ok_or_else(|| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.input_path_invalid",
                "controlled OCR input path cannot be represented losslessly",
            )
        })?;
        let request = LlmWorkbenchOcrTaskStartRequest {
            request_id: invocation.experiment_id.clone(),
            model_id: invocation
                .engine
                .map(|engine| engine.engine_id().to_owned()),
            input_path: input_path.to_owned(),
            source_sha256: invocation.source_sha256.clone(),
            continuation_hint: invocation.continuation_hint.clone(),
            chat_channel_id: None,
            chat_model_id: None,
            chat_definition_fingerprint: None,
        };
        request.validate().map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.workbench_request_invalid",
                error.to_string(),
            )
        })?;
        let mut task = self
            .port
            .ocr_task_start(&self.trace, &request)
            .map_err(|error| map_workbench_error(&error))?;
        validate_workbench_task(&task, invocation)?;
        loop {
            if let Some(error) = self.cancellation_error() {
                // The database control decision is authoritative. Workbench
                // cancellation is best-effort cleanup and must not replace a
                // stable user-cancel/pause result with a transport failure.
                let _ = self.cancel_workbench_task(invocation, &task);
                return Err(error);
            }
            match task.state {
                LlmWorkbenchOcrTaskState::Succeeded => break,
                LlmWorkbenchOcrTaskState::Failed => {
                    return Err(map_workbench_task_failure(task.error_code.as_deref()));
                }
                LlmWorkbenchOcrTaskState::Cancelled => {
                    return Err(Stage3OcrExperimentError::new(
                        Stage3OcrExperimentErrorKind::WorkerFailed,
                        "resource.stage3.ocr.workbench_cancelled",
                        "Workbench OCR task was cancelled before a result was available",
                    ));
                }
                LlmWorkbenchOcrTaskState::Queued
                | LlmWorkbenchOcrTaskState::Running
                | LlmWorkbenchOcrTaskState::Cancelling => {}
            }
            thread::sleep(Duration::from_millis(100));
            let previous_revision = task.revision;
            task = self
                .port
                .ocr_task_status(
                    &self.trace,
                    &LlmWorkbenchOcrTaskReference {
                        task_id: task.task_id.clone(),
                    },
                )
                .map_err(|error| map_workbench_error(&error))?;
            validate_workbench_task(&task, invocation)?;
            if task.revision < previous_revision {
                return Err(Stage3OcrExperimentError::new(
                    Stage3OcrExperimentErrorKind::Integrity,
                    "resource.stage3.ocr.workbench_task_revision_regressed",
                    "Workbench OCR task revision moved backwards",
                ));
            }
        }
        let result = self
            .port
            .ocr_task_result(
                &self.trace,
                &LlmWorkbenchOcrTaskReference {
                    task_id: task.task_id.clone(),
                },
            )
            .map_err(|error| map_workbench_error(&error))?;
        result.validate().map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidResponse,
                "resource.stage3.ocr.workbench_result_invalid",
                error.to_string(),
            )
        })?;
        validate_workbench_result(&result, &task, invocation)?;
        let resource_limit_enforced = result.resource_limit_enforced == Some(true);
        Ok(Stage3OcrHostExecution {
            resource_limit_enforced,
            result: map_workbench_result(result, &task)?,
        })
    }
}

impl<P: LlmWorkbenchOcrPort> WorkbenchStage3OcrHost<P> {
    fn cancel_workbench_task(
        &self,
        invocation: &Stage3OcrWorkerInvocation,
        task: &LlmWorkbenchOcrTaskSnapshot,
    ) -> Result<(), Stage3OcrExperimentError> {
        let mut cancelled = self
            .port
            .ocr_task_cancel(
                &self.trace,
                &LlmWorkbenchOcrTaskCancelRequest {
                    task_id: task.task_id.clone(),
                    // Cancellation is intentionally idempotent. A concurrent
                    // worker revision must not turn a user cancellation into a
                    // revision-conflict failure.
                    expected_revision: None,
                },
            )
            .map_err(|error| map_workbench_error(&error))?;
        validate_workbench_task(&cancelled, invocation)?;
        if cancelled.revision < task.revision {
            return Err(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::Integrity,
                "resource.stage3.ocr.workbench_task_revision_regressed",
                "Workbench OCR cancellation returned an older task revision",
            ));
        }

        // Give the Workbench worker a short opportunity to acknowledge the
        // cancellation. The durable cancellation request is already recorded,
        // so database indexing must not inherit the OCR model's full timeout.
        for _ in 0..10 {
            if matches!(
                cancelled.state,
                LlmWorkbenchOcrTaskState::Cancelled
                    | LlmWorkbenchOcrTaskState::Succeeded
                    | LlmWorkbenchOcrTaskState::Failed
            ) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
            let previous_revision = cancelled.revision;
            cancelled = self
                .port
                .ocr_task_status(
                    &self.trace,
                    &LlmWorkbenchOcrTaskReference {
                        task_id: task.task_id.clone(),
                    },
                )
                .map_err(|error| map_workbench_error(&error))?;
            validate_workbench_task(&cancelled, invocation)?;
            if cancelled.revision < previous_revision {
                return Err(Stage3OcrExperimentError::new(
                    Stage3OcrExperimentErrorKind::Integrity,
                    "resource.stage3.ocr.workbench_task_revision_regressed",
                    "Workbench OCR task revision moved backwards during cancellation",
                ));
            }
        }
        Ok(())
    }
}

fn validate_workbench_task(
    task: &LlmWorkbenchOcrTaskSnapshot,
    invocation: &Stage3OcrWorkerInvocation,
) -> Result<(), Stage3OcrExperimentError> {
    task.validate().map_err(|error| {
        Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidResponse,
            "resource.stage3.ocr.workbench_task_invalid",
            error.to_string(),
        )
    })?;
    if task.request_id != invocation.experiment_id
        || task.source_sha256 != invocation.source_sha256
        || (matches!(task.execution_kind, LlmWorkbenchOcrExecutionKind::LocalOcr)
            && invocation
                .engine
                .is_some_and(|engine| task.model_id != engine.engine_id()))
    {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::Integrity,
            "resource.stage3.ocr.workbench_task_fence_mismatch",
            "Workbench OCR task does not match the frozen Stage 3 request",
        ));
    }
    Ok(())
}

fn validate_workbench_result(
    result: &LlmWorkbenchOcrExecutionResult,
    task: &LlmWorkbenchOcrTaskSnapshot,
    invocation: &Stage3OcrWorkerInvocation,
) -> Result<(), Stage3OcrExperimentError> {
    let common_fence_matches = result.request_id == invocation.experiment_id
        && result.source_sha256 == invocation.source_sha256
        && result.model_id == task.model_id
        && result.execution_kind == task.execution_kind;
    let execution_fence_matches = match task.execution_kind {
        LlmWorkbenchOcrExecutionKind::LocalOcr => {
            let Some(frozen) = &task.frozen_execution else {
                return Err(workbench_result_fence_error());
            };
            invocation
                .engine
                .is_none_or(|engine| result.model_id == engine.engine_id())
                && result.engine_version == frozen.engine_version
                && result.model_revision == frozen.model_revision
                && result.model_digest_sha256.as_deref()
                    == Some(frozen.model_digest_sha256.as_str())
                && result.dependency_digest_sha256.as_deref()
                    == Some(frozen.dependency_digest_sha256.as_str())
        }
        LlmWorkbenchOcrExecutionKind::ChatForward => {
            let Some(route) = &task.frozen_chat_route else {
                return Err(workbench_result_fence_error());
            };
            result.model_id == route.model_id
                && result.model_revision.as_deref() == Some(route.definition_fingerprint.as_str())
                && result.model_digest_sha256.is_none()
                && result.dependency_digest_sha256.is_none()
        }
    };
    if common_fence_matches && execution_fence_matches {
        return Ok(());
    }
    Err(workbench_result_fence_error())
}

fn workbench_result_fence_error() -> Stage3OcrExperimentError {
    Stage3OcrExperimentError::new(
        Stage3OcrExperimentErrorKind::Integrity,
        "resource.stage3.ocr.workbench_result_fence_mismatch",
        "Workbench OCR result does not match the frozen Stage 3 invocation",
    )
}

fn map_workbench_task_failure(error_code: Option<&str>) -> Stage3OcrExperimentError {
    let code = error_code.unwrap_or("llm.workbench.ocr.task_failed");
    let kind = if code.contains("timed_out") {
        Stage3OcrExperimentErrorKind::TimedOut
    } else if code.contains("resource_limit") {
        Stage3OcrExperimentErrorKind::ResourceLimit
    } else if code.contains("digest") || code.contains("source_changed") || code.contains("fence") {
        Stage3OcrExperimentErrorKind::Integrity
    } else if code.contains("unavailable") {
        Stage3OcrExperimentErrorKind::Unavailable
    } else {
        Stage3OcrExperimentErrorKind::WorkerFailed
    };
    Stage3OcrExperimentError::new(kind, "resource.stage3.ocr.workbench_task_failed", code)
}

fn map_workbench_capability(
    snapshot: &LlmWorkbenchOcrCatalogSnapshot,
    engine: Stage3OcrExperimentEngine,
) -> Result<ResourceStage3OcrCapability, Stage3OcrExperimentError> {
    let expected_id = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID,
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID,
    };
    let model = snapshot
        .models
        .iter()
        .find(|model| model.model_id == expected_id)
        .ok_or_else(|| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::Unavailable,
                "resource.stage3.ocr.workbench_model_missing",
                "Workbench OCR registry omitted the requested standard model",
            )
        })?;
    let expected_kind = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => LlmWorkbenchOcrModelKind::LightweightCpu,
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => LlmWorkbenchOcrModelKind::VisionModel,
    };
    let expected_device = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => LlmWorkbenchOcrDevice::Cpu,
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => LlmWorkbenchOcrDevice::Cuda,
    };
    if model.model_kind != expected_kind
        || model.device != expected_device
        || model.config.downloads_allowed
        || !model.config.offline_only
    {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidResponse,
            "resource.stage3.ocr.workbench_model_invalid",
            "Workbench OCR model identity or offline policy is invalid",
        ));
    }
    Ok(ResourceStage3OcrCapability {
        engine_id: model.model_id.clone(),
        display_name: model.display_name.clone(),
        engine_kind: match model.model_kind {
            LlmWorkbenchOcrModelKind::LightweightCpu => ResourceStage3OcrEngineKind::LightweightCpu,
            LlmWorkbenchOcrModelKind::VisionModel => ResourceStage3OcrEngineKind::VisionModel,
        },
        availability: match model.availability {
            LlmWorkbenchOcrAvailability::Available => ResourceStage3OcrAvailability::Available,
            LlmWorkbenchOcrAvailability::Degraded => ResourceStage3OcrAvailability::Degraded,
            LlmWorkbenchOcrAvailability::Unavailable => ResourceStage3OcrAvailability::Unavailable,
        },
        device: match model.device {
            LlmWorkbenchOcrDevice::Cpu => ResourceStage3OcrDevice::Cpu,
            LlmWorkbenchOcrDevice::Cuda => ResourceStage3OcrDevice::Cuda,
        },
        engine_version: model.engine_version.clone(),
        model_id: Some(model.model_id.clone()),
        model_revision: model.model_revision.clone(),
        license_spdx: model.license_spdx.clone(),
        supports_images: model.supports_images,
        supports_pdf: model.supports_pdf,
        max_input_bytes: Some(model.config.max_input_bytes),
        reason_code: model.reason_code.clone(),
        detail: model.detail.clone(),
        checked_at_unix_ms: model.checked_at_unix_ms,
    })
}

fn map_workbench_result(
    result: LlmWorkbenchOcrExecutionResult,
    task: &LlmWorkbenchOcrTaskSnapshot,
) -> Result<ResourceStage3OcrResult, Stage3OcrExperimentError> {
    // These hashes belong to the Resource result contract, not to the Python
    // OCR wire. Project the already-validated frozen configuration only once.
    let config_bytes = serde_json::to_vec(&(
        "resource-stage3-workbench-config.v1",
        task.execution_kind,
        &task.model_id,
        &task.frozen_execution,
        &task.frozen_chat_route,
    ))
    .map_err(|error| {
        Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidResponse,
            "resource.stage3.ocr.result_invalid",
            error.to_string(),
        )
    })?;
    let mut mapped = ResourceStage3OcrResult {
        experiment_id: result.request_id,
        source_sha256: result.source_sha256,
        engine_id: result.model_id,
        engine_version: result.engine_version,
        model_revision: result.model_revision,
        model_digest_sha256: result.model_digest_sha256,
        dependency_digest_sha256: result.dependency_digest_sha256,
        config_sha256: sha256_hex(&config_bytes),
        pages: result
            .pages
            .into_iter()
            .map(|page| ResourceStage3OcrPage {
                page_index: page.page_index,
                width: page.width,
                height: page.height,
                source_sha256: page.source_sha256,
                text: page.text,
                regions: page
                    .regions
                    .into_iter()
                    .map(|region| ResourceStage3OcrRegion {
                        region_id: region.region_id,
                        order: region.order,
                        polygon: region
                            .polygon
                            .into_iter()
                            .map(|point| ResourceStage3OcrPoint {
                                x: point.x,
                                y: point.y,
                            })
                            .collect(),
                        text: region.text,
                        confidence: region.confidence,
                    })
                    .collect(),
                warnings: page.warnings,
            })
            .collect(),
        wall_time_ms: result.wall_time_ms,
        peak_rss_bytes: result.peak_rss_bytes,
        output_sha256: String::new(),
    };
    mapped.output_sha256 = result_output_sha256(&mapped)?;
    Ok(mapped)
}

fn map_workbench_error(error: &yichen_contracts::ErrorEnvelope) -> Stage3OcrExperimentError {
    let (kind, code) = match error.code.as_str() {
        "llm.workbench.ocr.worker_timed_out" | "llm.workbench.request_timed_out" => (
            Stage3OcrExperimentErrorKind::TimedOut,
            "resource.stage3.ocr.workbench_timed_out",
        ),
        "llm.workbench.ocr.resource_limit_exceeded"
        | "llm.workbench.ocr.resource_limit_not_enforced" => (
            Stage3OcrExperimentErrorKind::ResourceLimit,
            "resource.stage3.ocr.workbench_resource_limit",
        ),
        "llm.workbench.ocr.output_digest_mismatch"
        | "llm.workbench.ocr.result_fence_mismatch"
        | "llm.workbench.ocr.source_changed"
        | "llm.workbench.ocr.config_digest_mismatch" => (
            Stage3OcrExperimentErrorKind::Integrity,
            "resource.stage3.ocr.workbench_integrity_failed",
        ),
        "llm.workbench.ocr.worker_response_invalid" | "llm.workbench.response_invalid" => (
            Stage3OcrExperimentErrorKind::InvalidResponse,
            "resource.stage3.ocr.workbench_response_invalid",
        ),
        "llm.workbench.ocr.model_unknown"
        | "llm.workbench.ocr.model_unavailable"
        | "llm.workbench.ocr.worker_unavailable"
        | "llm.workbench.runtime_unavailable"
        | "llm.workbench.identity_changed" => (
            Stage3OcrExperimentErrorKind::Unavailable,
            "resource.stage3.ocr.workbench_unavailable",
        ),
        _ => (
            Stage3OcrExperimentErrorKind::WorkerFailed,
            "resource.stage3.ocr.workbench_failed",
        ),
    };
    Stage3OcrExperimentError::new(kind, code, error.code.clone())
}

pub struct Stage3OcrExperimentService<P> {
    host: P,
    allowed_input_root: PathBuf,
}

impl<P: Stage3OcrHostPort> Stage3OcrExperimentService<P> {
    pub fn new(host: P, allowed_input_root: impl Into<PathBuf>) -> Self {
        Self {
            host,
            allowed_input_root: allowed_input_root.into(),
        }
    }

    #[must_use]
    pub fn capabilities(&self, checked_at_unix_ms: u64) -> ResourceStage3OcrCapabilitySnapshot {
        let checked_at_unix_ms = checked_at_unix_ms.max(1);
        let limits = Stage3OcrExperimentLimits::default();
        let mut capabilities = vec![self.probe_or_unavailable(
            Stage3OcrExperimentEngine::PpOcrV5MobileCpu,
            checked_at_unix_ms,
            &limits,
        )];
        capabilities.push(self.probe_or_unavailable(
            Stage3OcrExperimentEngine::DeepSeekOcrGpu,
            checked_at_unix_ms,
            &limits,
        ));
        ResourceStage3OcrCapabilitySnapshot {
            capabilities,
            checked_at_unix_ms,
        }
    }

    pub fn execute(
        &self,
        request: &Stage3OcrExperimentRequest,
        checked_at_unix_ms: u64,
    ) -> Result<ResourceStage3OcrResult, Stage3OcrExperimentError> {
        let host_owns_execution_policy = self.host.owns_execution_policy();
        if !host_owns_execution_policy {
            validate_limits(&request.limits)?;
        }
        validate_local_identifier(&request.experiment_id)?;
        if request
            .continuation_hint
            .as_ref()
            .is_some_and(|hint| hint.chars().count() > 40 || hint.contains('\0'))
        {
            return Err(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.continuation_hint_invalid",
                "OCR continuation hint must contain at most 40 Unicode characters",
            ));
        }
        // 调用方不指定引擎时由工作台按其保存的默认渠道路由，资源管理器
        // 不关心、也不预检具体模型；工作台会在默认渠道不可用时返回错误。
        let capability = match (host_owns_execution_policy, request.engine) {
            // Workbench owns task admission and its frozen execution policy.
            // A catalog observation is informational and can be stale while a
            // standard task waits for its managed model snapshot.
            (true, _) => None,
            (false, Some(engine)) => {
                let capability = self
                    .host
                    .probe(engine, checked_at_unix_ms, &request.limits)?;
                validate_capability_identity(&capability, engine)?;
                let permitted = match engine {
                    Stage3OcrExperimentEngine::PpOcrV5MobileCpu => {
                        capability.availability == ResourceStage3OcrAvailability::Available
                    }
                    Stage3OcrExperimentEngine::DeepSeekOcrGpu => matches!(
                        capability.availability,
                        ResourceStage3OcrAvailability::Available
                            | ResourceStage3OcrAvailability::Degraded
                    ),
                };
                if !permitted {
                    return Err(Stage3OcrExperimentError::new(
                        Stage3OcrExperimentErrorKind::Unavailable,
                        "resource.stage3.ocr.engine_unavailable",
                        capability
                            .reason_code
                            .unwrap_or_else(|| "resource.stage3.ocr.engine_unavailable".to_owned()),
                    ));
                }
                Some(capability)
            }
            (false, None) => None,
        };

        let input_limit = if host_owns_execution_policy {
            capability
                .as_ref()
                .and_then(|capability| capability.max_input_bytes)
                .unwrap_or(STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES)
        } else {
            request.limits.max_input_bytes
        };
        let input_path =
            validate_and_resolve_input(&self.allowed_input_root, &request.input_path, input_limit)?;
        let source = fs::read(&input_path).map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.input_unreadable",
                error.to_string(),
            )
        })?;
        let source_sha256 = sha256_hex(&source);
        let timeout_ms = u64::try_from(request.limits.timeout.as_millis()).unwrap_or(u64::MAX);
        let config_sha256 = invocation_config_sha256(
            request.engine,
            request.continuation_hint.as_deref(),
            timeout_ms,
            request.limits.max_input_bytes,
            request.limits.max_output_bytes,
            request.limits.max_rss_bytes,
        );
        let invocation = Stage3OcrWorkerInvocation {
            protocol: "yichen.resource-stage3-ocr-worker.v1",
            operation: "execute",
            engine: request.engine,
            experiment_id: request.experiment_id.clone(),
            input_path,
            source_sha256: source_sha256.clone(),
            config_sha256: config_sha256.clone(),
            continuation_hint: request.continuation_hint.clone(),
            timeout_ms,
            max_input_bytes: request.limits.max_input_bytes,
            max_output_bytes: request.limits.max_output_bytes,
            max_rss_bytes: request.limits.max_rss_bytes,
        };
        let execution = self.host.execute(&invocation)?;
        // The trusted Workbench adapter validates local hard-limit evidence by
        // execution kind. CHAT forwarding does not claim a local OCR RSS cap.
        if !host_owns_execution_policy && !execution.resource_limit_enforced {
            return Err(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::ResourceLimit,
                "resource.stage3.ocr.resource_limit_not_enforced",
                "host did not prove the requested hard memory boundary",
            ));
        }
        execution.result.validate().map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidResponse,
                "resource.stage3.ocr.result_invalid",
                error.to_string(),
            )
        })?;
        // Workbench validates the actual execution kind and frozen route before
        // mapping its result; chat forwarding need not use the requested OCR model.
        if execution.result.experiment_id != request.experiment_id
            || (!host_owns_execution_policy
                && request
                    .engine
                    .is_some_and(|engine| execution.result.engine_id != engine.engine_id()))
            || execution.result.source_sha256 != source_sha256
            || (!host_owns_execution_policy && execution.result.config_sha256 != config_sha256)
            || (!host_owns_execution_policy
                && execution
                    .result
                    .peak_rss_bytes
                    .is_some_and(|peak| peak > request.limits.max_rss_bytes))
        {
            return Err(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::Integrity,
                "resource.stage3.ocr.result_fence_mismatch",
                "worker result does not match the frozen experiment invocation",
            ));
        }
        let expected_output_sha256 = result_output_sha256(&execution.result)?;
        if execution.result.output_sha256 != expected_output_sha256 {
            return Err(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::Integrity,
                "resource.stage3.ocr.output_digest_mismatch",
                "worker result output digest is invalid",
            ));
        }
        Ok(execution.result)
    }

    fn probe_or_unavailable(
        &self,
        engine: Stage3OcrExperimentEngine,
        checked_at_unix_ms: u64,
        limits: &Stage3OcrExperimentLimits,
    ) -> ResourceStage3OcrCapability {
        match self.host.probe(engine, checked_at_unix_ms, limits) {
            Ok(capability)
                if capability.validate().is_ok()
                    && validate_capability_identity(&capability, engine).is_ok() =>
            {
                capability
            }
            Ok(_) => unavailable_capability(
                engine,
                checked_at_unix_ms,
                "resource.stage3.ocr.probe_invalid",
                "OCR worker returned an invalid capability contract.",
            ),
            Err(error) => unavailable_capability(
                engine,
                checked_at_unix_ms,
                error.code(),
                "OCR worker capability probe did not complete.",
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubprocessStage3OcrHost {
    program: PathBuf,
    worker_script: PathBuf,
    poll_interval: Duration,
}

impl SubprocessStage3OcrHost {
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, worker_script: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            worker_script: worker_script.into(),
            poll_interval: Duration::from_millis(20),
        }
    }

    fn exchange(
        &self,
        request: &WorkerRequest<'_>,
        timeout: Duration,
        max_output_bytes: u64,
    ) -> Result<WorkerResponse, Stage3OcrExperimentError> {
        let request_bytes = serde_json::to_vec(request).map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.worker_request_invalid",
                error.to_string(),
            )
        })?;
        let mut command = Command::new(&self.program);
        command
            .arg(&self.worker_script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_worker_window(&mut command);
        let mut child = command.spawn().map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::Unavailable,
                "resource.stage3.ocr.worker_unavailable",
                error.to_string(),
            )
        })?;
        child
            .stdin
            .take()
            .ok_or_else(|| worker_failed("worker stdin is unavailable"))?
            .write_all(&request_bytes)
            .map_err(|error| worker_failed(error.to_string()))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| worker_failed("worker stdout is unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| worker_failed("worker stderr is unavailable"))?;
        let (stdout_sender, stdout_receiver) = mpsc::sync_channel(1);
        let (stderr_sender, stderr_receiver) = mpsc::sync_channel(1);
        let capture_limit = usize::try_from(max_output_bytes).unwrap_or(usize::MAX);
        thread::spawn(move || {
            let _ = stdout_sender.send(read_bounded(stdout, capture_limit));
        });
        thread::spawn(move || {
            let _ = stderr_sender.send(read_bounded(stderr, 64 * 1024));
        });

        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(self.poll_interval),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Stage3OcrExperimentError::new(
                        Stage3OcrExperimentErrorKind::TimedOut,
                        "resource.stage3.ocr.worker_timed_out",
                        "OCR worker exceeded its hard deadline",
                    ));
                }
                Err(error) => return Err(worker_failed(error.to_string())),
            }
        };
        let stdout = stdout_receiver
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| worker_failed("worker stdout capture did not finish"))??;
        let stderr = stderr_receiver
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| worker_failed("worker stderr capture did not finish"))??;
        if !status.success() {
            return Err(worker_failed(String::from_utf8_lossy(&stderr).into_owned()));
        }
        serde_json::from_slice(&stdout).map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidResponse,
                "resource.stage3.ocr.worker_response_invalid",
                error.to_string(),
            )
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

impl Stage3OcrHostPort for SubprocessStage3OcrHost {
    fn probe(
        &self,
        engine: Stage3OcrExperimentEngine,
        checked_at_unix_ms: u64,
        limits: &Stage3OcrExperimentLimits,
    ) -> Result<ResourceStage3OcrCapability, Stage3OcrExperimentError> {
        if engine == Stage3OcrExperimentEngine::DeepSeekOcrGpu
            && !cfg!(feature = "deepseek-ocr-nvidia-gpu")
        {
            return Ok(unavailable_capability(
                engine,
                checked_at_unix_ms,
                "resource.stage3.ocr.deepseek_feature_disabled",
                "DeepSeek-OCR NVIDIA GPU is compile-time feature gated and disabled.",
            ));
        }
        let request = WorkerRequest::probe(engine, checked_at_unix_ms, limits);
        let response = self.exchange(&request, Duration::from_secs(10), 1024 * 1024)?;
        if !response.ok {
            return Err(response.into_error());
        }
        response.capability.ok_or_else(|| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidResponse,
                "resource.stage3.ocr.worker_response_invalid",
                "probe response omitted capability",
            )
        })
    }

    fn execute(
        &self,
        invocation: &Stage3OcrWorkerInvocation,
    ) -> Result<Stage3OcrHostExecution, Stage3OcrExperimentError> {
        let Some(engine) = invocation.engine else {
            return Err(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.engine_required",
                "subprocess OCR host requires an explicit engine",
            ));
        };
        let limits = Stage3OcrExperimentLimits {
            timeout: Duration::from_millis(invocation.timeout_ms),
            max_input_bytes: invocation.max_input_bytes,
            max_output_bytes: invocation.max_output_bytes,
            max_rss_bytes: invocation.max_rss_bytes,
        };
        let request = WorkerRequest {
            protocol: invocation.protocol,
            operation: invocation.operation,
            engine,
            checked_at_unix_ms: None,
            invocation: Some(invocation),
            limits: WorkerLimits::from(&limits),
        };
        let response = self.exchange(
            &request,
            Duration::from_millis(invocation.timeout_ms),
            invocation.max_output_bytes,
        )?;
        if !response.ok {
            return Err(response.into_error());
        }
        Ok(Stage3OcrHostExecution {
            result: response.result.ok_or_else(|| {
                Stage3OcrExperimentError::new(
                    Stage3OcrExperimentErrorKind::InvalidResponse,
                    "resource.stage3.ocr.worker_response_invalid",
                    "execute response omitted result",
                )
            })?,
            resource_limit_enforced: response.resource_limit_enforced,
        })
    }
}

#[derive(Serialize)]
struct WorkerRequest<'a> {
    protocol: &'static str,
    operation: &'static str,
    engine: Stage3OcrExperimentEngine,
    checked_at_unix_ms: Option<u64>,
    invocation: Option<&'a Stage3OcrWorkerInvocation>,
    limits: WorkerLimits,
}

impl WorkerRequest<'_> {
    fn probe(
        engine: Stage3OcrExperimentEngine,
        checked_at_unix_ms: u64,
        limits: &Stage3OcrExperimentLimits,
    ) -> Self {
        Self {
            protocol: "yichen.resource-stage3-ocr-worker.v1",
            operation: "probe",
            engine,
            checked_at_unix_ms: Some(checked_at_unix_ms),
            invocation: None,
            limits: WorkerLimits::from(limits),
        }
    }
}

#[derive(Serialize)]
struct WorkerLimits {
    timeout_ms: u64,
    max_input_bytes: u64,
    max_output_bytes: u64,
    max_rss_bytes: u64,
}

impl From<&Stage3OcrExperimentLimits> for WorkerLimits {
    fn from(value: &Stage3OcrExperimentLimits) -> Self {
        Self {
            timeout_ms: u64::try_from(value.timeout.as_millis()).unwrap_or(u64::MAX),
            max_input_bytes: value.max_input_bytes,
            max_output_bytes: value.max_output_bytes,
            max_rss_bytes: value.max_rss_bytes,
        }
    }
}

#[derive(Deserialize)]
struct WorkerResponse {
    ok: bool,
    #[serde(default)]
    resource_limit_enforced: bool,
    capability: Option<ResourceStage3OcrCapability>,
    result: Option<ResourceStage3OcrResult>,
    code: Option<String>,
    detail: Option<String>,
}

impl WorkerResponse {
    fn into_error(self) -> Stage3OcrExperimentError {
        let code = self.code.unwrap_or_default();
        let detail = self
            .detail
            .unwrap_or_else(|| "OCR worker failed".to_owned());
        match code.as_str() {
            "resource.stage3.ocr.worker_timed_out" => Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::TimedOut,
                "resource.stage3.ocr.worker_timed_out",
                detail,
            ),
            "resource.stage3.ocr.resource_limit_exceeded" => Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::ResourceLimit,
                "resource.stage3.ocr.resource_limit_exceeded",
                detail,
            ),
            _ => worker_failed(detail),
        }
    }
}

fn validate_limits(limits: &Stage3OcrExperimentLimits) -> Result<(), Stage3OcrExperimentError> {
    if limits.timeout.is_zero()
        || limits.timeout > STAGE3_OCR_MAX_TIMEOUT
        || limits.max_input_bytes == 0
        || limits.max_input_bytes > STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES
        || limits.max_output_bytes == 0
        || limits.max_output_bytes > STAGE3_OCR_DEFAULT_MAX_OUTPUT_BYTES
        || limits.max_rss_bytes < 256 * 1024 * 1024
        || limits.max_rss_bytes > 32 * 1024 * 1024 * 1024
    {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidRequest,
            "resource.stage3.ocr.limits_invalid",
            "OCR limits exceed the controlled experiment envelope",
        ));
    }
    Ok(())
}

fn validate_local_identifier(value: &str) -> Result<(), Stage3OcrExperimentError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidRequest,
            "resource.stage3.ocr.experiment_id_invalid",
            "experiment ID must be a bounded portable identifier",
        ));
    }
    Ok(())
}

fn validate_and_resolve_input(
    allowed_root: &Path,
    input_path: &Path,
    max_input_bytes: u64,
) -> Result<PathBuf, Stage3OcrExperimentError> {
    let root = allowed_root.canonicalize().map_err(|error| {
        Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidRequest,
            "resource.stage3.ocr.input_root_invalid",
            error.to_string(),
        )
    })?;
    let input = input_path.canonicalize().map_err(|error| {
        Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidRequest,
            "resource.stage3.ocr.input_invalid",
            error.to_string(),
        )
    })?;
    if !input.starts_with(&root) || !input.is_file() {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidRequest,
            "resource.stage3.ocr.input_outside_controlled_root",
            "OCR input must resolve to a file inside the controlled root",
        ));
    }
    let extension = input
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !SUPPORTED_IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::Unsupported,
            "resource.stage3.ocr.input_type_unsupported",
            "controlled OCR v1 accepts image files only",
        ));
    }
    let byte_length = input
        .metadata()
        .map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidRequest,
                "resource.stage3.ocr.input_invalid",
                error.to_string(),
            )
        })?
        .len();
    if byte_length == 0 || byte_length > max_input_bytes {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidRequest,
            "resource.stage3.ocr.input_size_invalid",
            "OCR input is empty or exceeds the configured byte limit",
        ));
    }
    Ok(input)
}

fn validate_capability_identity(
    capability: &ResourceStage3OcrCapability,
    engine: Stage3OcrExperimentEngine,
) -> Result<(), Stage3OcrExperimentError> {
    capability.validate().map_err(|error| {
        Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidResponse,
            "resource.stage3.ocr.capability_invalid",
            error.to_string(),
        )
    })?;
    let expected_kind = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => ResourceStage3OcrEngineKind::LightweightCpu,
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => ResourceStage3OcrEngineKind::VisionModel,
    };
    let expected_device = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => ResourceStage3OcrDevice::Cpu,
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => ResourceStage3OcrDevice::Cuda,
    };
    if capability.engine_id != engine.engine_id()
        || capability.engine_kind != expected_kind
        || capability.device != expected_device
    {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::InvalidResponse,
            "resource.stage3.ocr.capability_identity_mismatch",
            "worker capability does not match the requested engine",
        ));
    }
    Ok(())
}

fn unavailable_capability(
    engine: Stage3OcrExperimentEngine,
    checked_at_unix_ms: u64,
    reason_code: &str,
    detail: &str,
) -> ResourceStage3OcrCapability {
    let (display_name, engine_kind, model_id, license_spdx) = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => (
            "PP-OCRv5 mobile CPU",
            ResourceStage3OcrEngineKind::LightweightCpu,
            Some("pp-ocrv5-mobile".to_owned()),
            "Apache-2.0",
        ),
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => (
            "DeepSeek-OCR NVIDIA GPU",
            ResourceStage3OcrEngineKind::VisionModel,
            Some("deepseek-ai/DeepSeek-OCR".to_owned()),
            "MIT",
        ),
    };
    let device = match engine {
        Stage3OcrExperimentEngine::PpOcrV5MobileCpu => ResourceStage3OcrDevice::Cpu,
        Stage3OcrExperimentEngine::DeepSeekOcrGpu => ResourceStage3OcrDevice::Cuda,
    };
    ResourceStage3OcrCapability {
        engine_id: engine.engine_id().to_owned(),
        display_name: display_name.to_owned(),
        engine_kind,
        availability: ResourceStage3OcrAvailability::Unavailable,
        device,
        engine_version: None,
        model_id,
        model_revision: None,
        license_spdx: license_spdx.to_owned(),
        supports_images: true,
        supports_pdf: false,
        max_input_bytes: Some(STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES),
        reason_code: Some(reason_code.to_owned()),
        detail: detail.to_owned(),
        checked_at_unix_ms: checked_at_unix_ms.max(1),
    }
}

fn invocation_config_sha256(
    engine: Option<Stage3OcrExperimentEngine>,
    continuation_hint: Option<&str>,
    timeout_ms: u64,
    max_input_bytes: u64,
    max_output_bytes: u64,
    max_rss_bytes: u64,
) -> String {
    let engine_token = engine.map_or("workbench-default", |engine| engine.engine_id());
    let continuation_hint = continuation_hint.unwrap_or_default();
    sha256_hex(
        format!(
            "v2\n{}\n{}\n{}\n{timeout_ms}\n{max_input_bytes}\n{max_output_bytes}\n{max_rss_bytes}\n",
            engine_token,
            continuation_hint.len(),
            continuation_hint,
        )
        .as_bytes(),
    )
}

fn result_output_sha256(
    result: &ResourceStage3OcrResult,
) -> Result<String, Stage3OcrExperimentError> {
    let mut normalized = result.clone();
    normalized.output_sha256.clear();
    serde_json::to_vec(&normalized)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|error| {
            Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::InvalidResponse,
                "resource.stage3.ocr.result_invalid",
                error.to_string(),
            )
        })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

fn read_bounded(mut reader: impl Read, limit: usize) -> Result<Vec<u8>, Stage3OcrExperimentError> {
    let mut captured = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];
    let mut total = 0_usize;
    let mut exceeded = false;
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|error| worker_failed(error.to_string()))?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(count);
        if total > limit {
            exceeded = true;
            continue;
        }
        captured.extend_from_slice(&buffer[..count]);
    }
    if exceeded {
        return Err(Stage3OcrExperimentError::new(
            Stage3OcrExperimentErrorKind::ResourceLimit,
            "resource.stage3.ocr.worker_output_too_large",
            "OCR worker output exceeded its byte boundary",
        ));
    }
    Ok(captured)
}

fn worker_failed(detail: impl Into<String>) -> Stage3OcrExperimentError {
    Stage3OcrExperimentError::new(
        Stage3OcrExperimentErrorKind::WorkerFailed,
        "resource.stage3.ocr.worker_failed",
        detail,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use yichen_contracts::{
        LLM_WORKBENCH_OCR_LOCAL_CHANNEL_ID, LLM_WORKBENCH_OCR_PROTOCOL,
        LlmWorkbenchOcrExecutionPolicy, LlmWorkbenchOcrFrozenChatRoute,
        LlmWorkbenchOcrFrozenExecution, LlmWorkbenchOcrModelConfig, LlmWorkbenchOcrModelDescriptor,
        LlmWorkbenchOcrPage, LlmWorkbenchOcrPoint, LlmWorkbenchOcrPolicyUpdateRequest,
        LlmWorkbenchOcrRegion, LlmWorkbenchOcrTaskCancelRequest, LlmWorkbenchOcrTaskListRequest,
        LlmWorkbenchOcrTaskListSnapshot,
    };

    use super::*;

    #[test]
    fn packaged_ocr_worker_is_spawned_without_a_windows_console() {
        let source = include_str!("ocr.rs");
        let exchange = source
            .split("fn exchange")
            .nth(1)
            .expect("OCR exchange")
            .split("impl Stage3OcrHostPort")
            .next()
            .expect("exchange boundary");
        assert!(exchange.contains("hide_worker_window(&mut command)"));
        assert!(source.contains("command.creation_flags(CREATE_NO_WINDOW)"));
    }

    struct FakeHost {
        availability: ResourceStage3OcrAvailability,
        execute_count: AtomicUsize,
        execution_error: Option<Stage3OcrExperimentError>,
        result_transform: Option<fn(&mut ResourceStage3OcrResult)>,
    }

    #[derive(Clone, Default)]
    struct FakeWorkbenchOcrPort {
        catalog_calls: Arc<AtomicUsize>,
        execute_calls: Arc<AtomicUsize>,
        cancel_calls: Arc<AtomicUsize>,
        start_running: bool,
        catalog_pp_reason_code: Option<&'static str>,
        start_failure_code: Option<&'static str>,
        task: Arc<Mutex<Option<LlmWorkbenchOcrTaskSnapshot>>>,
        task_transform: Option<fn(&mut LlmWorkbenchOcrTaskSnapshot)>,
        result_transform: Option<fn(&mut LlmWorkbenchOcrExecutionResult)>,
    }

    impl LlmWorkbenchOcrPort for FakeWorkbenchOcrPort {
        fn ocr_catalog(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrCatalogRequest,
        ) -> Result<LlmWorkbenchOcrCatalogSnapshot, Box<yichen_contracts::ErrorEnvelope>> {
            self.catalog_calls.fetch_add(1, Ordering::SeqCst);
            let checked_at = request.checked_at_unix_ms.unwrap_or(1).max(1);
            let mut catalog = workbench_catalog(checked_at);
            if let Some(reason_code) = self.catalog_pp_reason_code {
                catalog.models[0] = workbench_model(
                    LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID,
                    LlmWorkbenchOcrAvailability::Unavailable,
                    checked_at,
                );
                catalog.models[0].reason_code = Some(reason_code.to_owned());
            }
            Ok(catalog)
        }

        fn ocr_task_start(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrTaskStartRequest,
        ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<yichen_contracts::ErrorEnvelope>> {
            self.execute_calls.fetch_add(1, Ordering::SeqCst);
            let running = self.start_running;
            let failure_code = self.start_failure_code;
            let mut task = LlmWorkbenchOcrTaskSnapshot {
                protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
                task_id: format!("task-{}", request.request_id),
                request_id: request.request_id.clone(),
                state: if failure_code.is_some() {
                    LlmWorkbenchOcrTaskState::Failed
                } else if running {
                    LlmWorkbenchOcrTaskState::Running
                } else {
                    LlmWorkbenchOcrTaskState::Succeeded
                },
                revision: 1,
                model_id: request.model_id.clone().unwrap_or_default(),
                source_sha256: request.source_sha256.clone(),
                source_size_bytes: 1,
                execution_kind: LlmWorkbenchOcrExecutionKind::LocalOcr,
                frozen_execution: failure_code
                    .is_none()
                    .then(|| LlmWorkbenchOcrFrozenExecution {
                        engine_version: "1.0.0".to_owned(),
                        model_revision: Some("fixture".to_owned()),
                        model_digest_sha256: "c".repeat(64),
                        dependency_digest_sha256: "d".repeat(64),
                        policy: workbench_policy(1),
                    }),
                frozen_chat_route: None,
                attempt_count: u32::from(failure_code.is_none()),
                created_at_unix_ms: 1,
                updated_at_unix_ms: 2,
                started_at_unix_ms: failure_code.is_none().then_some(1),
                completed_at_unix_ms: (failure_code.is_some() || !running).then_some(2),
                cancel_requested: false,
                resources_released: !running,
                error_code: failure_code.map(str::to_owned),
                result_available: failure_code.is_none() && !running,
            };
            if let Some(transform) = self.task_transform {
                transform(&mut task);
            }
            task.validate().expect("valid fixture task");
            *self.task.lock().expect("fixture task lock") = Some(task.clone());
            Ok(task)
        }

        fn ocr_task_status(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrTaskReference,
        ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<yichen_contracts::ErrorEnvelope>> {
            let task = self
                .task
                .lock()
                .expect("fixture task lock")
                .clone()
                .expect("fixture task exists");
            assert_eq!(request.task_id, task.task_id);
            Ok(task)
        }

        fn ocr_task_list(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrTaskListRequest,
        ) -> Result<LlmWorkbenchOcrTaskListSnapshot, Box<yichen_contracts::ErrorEnvelope>> {
            let tasks = self
                .task
                .lock()
                .expect("fixture task lock")
                .clone()
                .into_iter()
                .take(request.limit as usize)
                .collect::<Vec<_>>();
            Ok(LlmWorkbenchOcrTaskListSnapshot {
                protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
                total_count: tasks.len() as u32,
                tasks,
            })
        }

        fn ocr_task_cancel(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrTaskCancelRequest,
        ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<yichen_contracts::ErrorEnvelope>> {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
            let mut guard = self.task.lock().expect("fixture task lock");
            let mut task = guard.clone().expect("fixture task exists");
            assert_eq!(request.task_id, task.task_id);
            task.state = LlmWorkbenchOcrTaskState::Cancelled;
            task.revision += 1;
            task.cancel_requested = true;
            task.completed_at_unix_ms = Some(3);
            task.error_code = Some("llm.workbench.ocr.cancelled".to_owned());
            task.result_available = false;
            *guard = Some(task.clone());
            Ok(task)
        }

        fn ocr_task_result(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrTaskReference,
        ) -> Result<LlmWorkbenchOcrExecutionResult, Box<yichen_contracts::ErrorEnvelope>> {
            let task = self
                .task
                .lock()
                .expect("fixture task lock")
                .clone()
                .expect("fixture task exists");
            assert_eq!(request.task_id, task.task_id);
            let frozen = task.frozen_execution.as_ref();
            let mut raw = ResourceStage3OcrResult {
                experiment_id: task.request_id.clone(),
                source_sha256: task.source_sha256.clone(),
                engine_id: task.model_id.clone(),
                engine_version: frozen.map_or_else(
                    || "workbench-chat-forward.v1".to_owned(),
                    |value| value.engine_version.clone(),
                ),
                model_revision: frozen.map_or_else(
                    || {
                        Some(
                            task.frozen_chat_route
                                .as_ref()
                                .expect("fixture chat route")
                                .definition_fingerprint
                                .clone(),
                        )
                    },
                    |value| value.model_revision.clone(),
                ),
                model_digest_sha256: frozen.map(|value| value.model_digest_sha256.clone()),
                dependency_digest_sha256: frozen
                    .map(|value| value.dependency_digest_sha256.clone()),
                config_sha256: "e".repeat(64),
                pages: vec![ResourceStage3OcrPage {
                    page_index: 0,
                    width: 10,
                    height: 10,
                    source_sha256: task.source_sha256.clone(),
                    text: "fixture".to_owned(),
                    regions: vec![ResourceStage3OcrRegion {
                        region_id: "region-0".to_owned(),
                        order: 0,
                        polygon: vec![
                            ResourceStage3OcrPoint { x: 0, y: 0 },
                            ResourceStage3OcrPoint { x: 10, y: 0 },
                            ResourceStage3OcrPoint { x: 10, y: 10 },
                        ],
                        text: "fixture".to_owned(),
                        confidence: Some(1.0),
                    }],
                    warnings: Vec::new(),
                }],
                wall_time_ms: 1,
                peak_rss_bytes: Some(256 * 1024 * 1024),
                output_sha256: "0".repeat(64),
            };
            raw.output_sha256 = result_output_sha256(&raw).expect("fixture digest");
            let mut result = LlmWorkbenchOcrExecutionResult {
                request_id: raw.experiment_id,
                source_sha256: raw.source_sha256.clone(),
                model_id: raw.engine_id,
                execution_kind: task.execution_kind,
                engine_version: raw.engine_version,
                model_revision: raw.model_revision,
                model_digest_sha256: raw.model_digest_sha256,
                dependency_digest_sha256: raw.dependency_digest_sha256,
                pages: raw
                    .pages
                    .into_iter()
                    .map(|page| LlmWorkbenchOcrPage {
                        page_index: page.page_index,
                        width: page.width,
                        height: page.height,
                        source_sha256: page.source_sha256,
                        text: page.text,
                        regions: page
                            .regions
                            .into_iter()
                            .map(|region| LlmWorkbenchOcrRegion {
                                region_id: region.region_id,
                                order: region.order,
                                polygon: region
                                    .polygon
                                    .into_iter()
                                    .map(|point| LlmWorkbenchOcrPoint {
                                        x: point.x,
                                        y: point.y,
                                    })
                                    .collect(),
                                text: region.text,
                                confidence: region.confidence,
                            })
                            .collect(),
                        warnings: page.warnings,
                    })
                    .collect(),
                wall_time_ms: raw.wall_time_ms,
                peak_rss_bytes: raw.peak_rss_bytes,
                resource_limit_enforced: frozen.map(|_| true),
            };
            if let Some(transform) = self.result_transform {
                transform(&mut result);
            }
            Ok(result)
        }

        fn ocr_policy_update(
            &self,
            _trace: &TraceContext,
            request: &LlmWorkbenchOcrPolicyUpdateRequest,
        ) -> Result<LlmWorkbenchOcrModelDescriptor, Box<yichen_contracts::ErrorEnvelope>> {
            let mut model =
                workbench_model(&request.model_id, LlmWorkbenchOcrAvailability::Available, 1);
            model.policy = LlmWorkbenchOcrExecutionPolicy {
                policy_revision: request.expected_revision.saturating_add(1),
                timeout_ms: request.timeout_ms,
                max_input_bytes: request.max_input_bytes,
                max_output_bytes: request.max_output_bytes,
                max_rss_bytes: request.max_rss_bytes,
            };
            Ok(model)
        }
    }

    fn workbench_policy(policy_revision: u64) -> LlmWorkbenchOcrExecutionPolicy {
        LlmWorkbenchOcrExecutionPolicy {
            policy_revision,
            timeout_ms: 120_000,
            max_input_bytes: STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes: 3 * 1024 * 1024,
            max_rss_bytes: STAGE3_OCR_DEFAULT_MAX_RSS_BYTES,
        }
    }

    fn workbench_model(
        model_id: &str,
        availability: LlmWorkbenchOcrAvailability,
        checked_at_unix_ms: u64,
    ) -> LlmWorkbenchOcrModelDescriptor {
        let (model_kind, device) = if model_id == LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID {
            (
                LlmWorkbenchOcrModelKind::VisionModel,
                LlmWorkbenchOcrDevice::Cuda,
            )
        } else {
            (
                LlmWorkbenchOcrModelKind::LightweightCpu,
                LlmWorkbenchOcrDevice::Cpu,
            )
        };
        LlmWorkbenchOcrModelDescriptor {
            model_id: model_id.to_owned(),
            display_name: model_id.to_owned(),
            channel_id: LLM_WORKBENCH_OCR_LOCAL_CHANNEL_ID.to_owned(),
            model_kind,
            availability,
            device,
            engine_version: (availability != LlmWorkbenchOcrAvailability::Unavailable)
                .then(|| "1.0.0".to_owned()),
            model_revision: None,
            model_digest_sha256: (availability != LlmWorkbenchOcrAvailability::Unavailable)
                .then(|| "c".repeat(64)),
            dependency_digest_sha256: (availability != LlmWorkbenchOcrAvailability::Unavailable)
                .then(|| "d".repeat(64)),
            license_spdx: "Apache-2.0".to_owned(),
            supports_images: true,
            supports_pdf: false,
            reason_code: (availability != LlmWorkbenchOcrAvailability::Available)
                .then(|| "llm.workbench.ocr.fixture_unavailable".to_owned()),
            detail: "fixture".to_owned(),
            config: LlmWorkbenchOcrModelConfig {
                config_schema_version: 1,
                offline_only: true,
                downloads_allowed: false,
                default_timeout_ms: 120_000,
                max_timeout_ms: 30 * 60 * 1_000,
                max_input_bytes: STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES,
                max_output_bytes: 3 * 1024 * 1024,
                default_max_rss_bytes: STAGE3_OCR_DEFAULT_MAX_RSS_BYTES,
            },
            policy: workbench_policy(1),
            checked_at_unix_ms,
        }
    }

    fn workbench_catalog(checked_at_unix_ms: u64) -> LlmWorkbenchOcrCatalogSnapshot {
        LlmWorkbenchOcrCatalogSnapshot {
            protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
            models: vec![
                workbench_model(
                    LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID,
                    LlmWorkbenchOcrAvailability::Available,
                    checked_at_unix_ms,
                ),
                workbench_model(
                    LLM_WORKBENCH_DEEPSEEK_OCR_NVIDIA_GPU_MODEL_ID,
                    LlmWorkbenchOcrAvailability::Unavailable,
                    checked_at_unix_ms,
                ),
            ],
            checked_at_unix_ms,
        }
    }

    impl FakeHost {
        fn new(availability: ResourceStage3OcrAvailability) -> Self {
            Self {
                availability,
                execute_count: AtomicUsize::new(0),
                execution_error: None,
                result_transform: None,
            }
        }
    }

    impl Stage3OcrHostPort for FakeHost {
        fn probe(
            &self,
            engine: Stage3OcrExperimentEngine,
            checked_at_unix_ms: u64,
            _limits: &Stage3OcrExperimentLimits,
        ) -> Result<ResourceStage3OcrCapability, Stage3OcrExperimentError> {
            let mut value = unavailable_capability(
                engine,
                checked_at_unix_ms,
                "resource.stage3.ocr.test_unavailable",
                "test",
            );
            value.availability = self.availability;
            if self.availability == ResourceStage3OcrAvailability::Available {
                value.engine_version = Some("1.0.0".to_owned());
                value.reason_code = None;
            }
            Ok(value)
        }

        fn execute(
            &self,
            invocation: &Stage3OcrWorkerInvocation,
        ) -> Result<Stage3OcrHostExecution, Stage3OcrExperimentError> {
            self.execute_count.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = &self.execution_error {
                return Err(error.clone());
            }
            let mut result = ResourceStage3OcrResult {
                experiment_id: invocation.experiment_id.clone(),
                source_sha256: invocation.source_sha256.clone(),
                engine_id: invocation
                    .engine
                    .map(|engine| engine.engine_id().to_owned())
                    .unwrap_or_default(),
                engine_version: "1.0.0".to_owned(),
                model_revision: None,
                model_digest_sha256: None,
                dependency_digest_sha256: None,
                config_sha256: invocation.config_sha256.clone(),
                pages: vec![ResourceStage3OcrPage {
                    page_index: 0,
                    width: 1,
                    height: 1,
                    source_sha256: invocation.source_sha256.clone(),
                    text: "x".to_owned(),
                    regions: vec![ResourceStage3OcrRegion {
                        region_id: "region-0".to_owned(),
                        order: 0,
                        polygon: vec![
                            ResourceStage3OcrPoint { x: 0, y: 0 },
                            ResourceStage3OcrPoint { x: 1, y: 0 },
                            ResourceStage3OcrPoint { x: 1, y: 1 },
                        ],
                        text: "x".to_owned(),
                        confidence: Some(1.0),
                    }],
                    warnings: vec![],
                }],
                wall_time_ms: 1,
                peak_rss_bytes: Some(256 * 1024 * 1024),
                output_sha256: "0".repeat(64),
            };
            result.output_sha256 = result_output_sha256(&result).expect("digest");
            if let Some(transform) = self.result_transform {
                transform(&mut result);
            }
            Ok(Stage3OcrHostExecution {
                result,
                resource_limit_enforced: true,
            })
        }
    }

    fn controlled_image() -> (PathBuf, PathBuf) {
        static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(1);
        let root = std::env::temp_dir().join(format!(
            "yichen-stage3-ocr-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("create controlled root");
        let image = root.join("page.png");
        fs::write(&image, b"not-a-real-image-but-host-is-mocked").expect("write image");
        (root, image)
    }

    #[test]
    fn capabilities_are_projected_from_the_host_for_both_registered_models() {
        let (root, _) = controlled_image();
        let service = Stage3OcrExperimentService::new(
            FakeHost::new(ResourceStage3OcrAvailability::Available),
            root,
        );
        let snapshot = service.capabilities(10);
        snapshot.validate().expect("valid snapshot");
        assert_eq!(snapshot.capabilities.len(), 2);
        assert_eq!(
            snapshot.capabilities[0].availability,
            ResourceStage3OcrAvailability::Available
        );
        assert_eq!(
            snapshot.capabilities[1].availability,
            ResourceStage3OcrAvailability::Available
        );
        assert_eq!(
            snapshot.capabilities[0].device,
            ResourceStage3OcrDevice::Cpu
        );
        assert_eq!(
            snapshot.capabilities[1].engine_id,
            STAGE3_DEEPSEEK_OCR_NVIDIA_GPU_ENGINE_ID
        );
        assert_eq!(
            snapshot.capabilities[1].device,
            ResourceStage3OcrDevice::Cuda
        );
    }

    #[test]
    fn deepseek_gpu_has_no_deserializable_cpu_execution_alias() {
        assert_eq!(
            serde_json::to_string(&Stage3OcrExperimentEngine::DeepSeekOcrGpu)
                .expect("serialize GPU engine"),
            "\"deep_seek_ocr_gpu\""
        );
        assert!(
            serde_json::from_str::<Stage3OcrExperimentEngine>("\"deep_seek_ocr_cpu\"").is_err()
        );

        let mut capability = unavailable_capability(
            Stage3OcrExperimentEngine::DeepSeekOcrGpu,
            10,
            "resource.stage3.ocr.test_unavailable",
            "test",
        );
        validate_capability_identity(&capability, Stage3OcrExperimentEngine::DeepSeekOcrGpu)
            .expect("CUDA capability identity");
        capability.device = ResourceStage3OcrDevice::Cpu;
        assert!(
            validate_capability_identity(&capability, Stage3OcrExperimentEngine::DeepSeekOcrGpu)
                .is_err()
        );
    }

    #[test]
    fn stage3_uses_the_standard_workbench_ocr_port_for_probe_and_execute() {
        let (root, image) = controlled_image();
        let catalog_calls = Arc::new(AtomicUsize::new(0));
        let execute_calls = Arc::new(AtomicUsize::new(0));
        let port = FakeWorkbenchOcrPort {
            catalog_calls: Arc::clone(&catalog_calls),
            execute_calls: Arc::clone(&execute_calls),
            cancel_calls: Arc::new(AtomicUsize::new(0)),
            start_running: false,
            catalog_pp_reason_code: None,
            start_failure_code: None,
            task: Arc::new(Mutex::new(None)),
            ..Default::default()
        };
        let host = WorkbenchStage3OcrHost::new(
            port,
            TraceContext {
                trace_id: "1".repeat(32),
                span_id: "2".repeat(16),
                parent_span_id: None,
            },
        );
        let service = Stage3OcrExperimentService::new(host, root);

        let capabilities = service.capabilities(10);
        assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
        assert_eq!(capabilities.capabilities.len(), 2);
        assert_eq!(
            capabilities.capabilities[1].availability,
            ResourceStage3OcrAvailability::Unavailable
        );

        let result = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-workbench-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect("Workbench-backed Stage 3 OCR result");

        result.validate().expect("valid mapped result");
        assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
        assert_eq!(execute_calls.load(Ordering::SeqCst), 1);
        assert_eq!(result.engine_id, LLM_WORKBENCH_PP_OCRV5_MOBILE_CPU_MODEL_ID);
    }

    #[test]
    fn workbench_catalog_unavailability_does_not_replace_task_admission() {
        let (root, image) = controlled_image();
        let catalog_calls = Arc::new(AtomicUsize::new(0));
        let execute_calls = Arc::new(AtomicUsize::new(0));
        let port = FakeWorkbenchOcrPort {
            catalog_calls: Arc::clone(&catalog_calls),
            execute_calls: Arc::clone(&execute_calls),
            cancel_calls: Arc::new(AtomicUsize::new(0)),
            start_running: false,
            catalog_pp_reason_code: Some("llm.workbench.ocr.model_preparing"),
            start_failure_code: Some("llm.workbench.ocr.python_dependency_missing"),
            task: Arc::new(Mutex::new(None)),
            ..Default::default()
        };
        let host = WorkbenchStage3OcrHost::new(
            port,
            TraceContext {
                trace_id: "5".repeat(32),
                span_id: "6".repeat(16),
                parent_span_id: None,
            },
        );
        let service = Stage3OcrExperimentService::new(host, root);

        let capabilities = service.capabilities(10);
        assert_eq!(
            capabilities.capabilities[0].availability,
            ResourceStage3OcrAvailability::Unavailable
        );
        assert_eq!(
            capabilities.capabilities[0].reason_code.as_deref(),
            Some("llm.workbench.ocr.model_preparing")
        );

        let error = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-workbench-pending-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect_err("Workbench terminal failure must be preserved");

        assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
        assert_eq!(execute_calls.load(Ordering::SeqCst), 1);
        assert_eq!(error.code(), "resource.stage3.ocr.workbench_task_failed");
        assert_eq!(
            error.detail(),
            "llm.workbench.ocr.python_dependency_missing"
        );
    }

    struct CancelAfterStartProbe {
        calls: AtomicUsize,
    }

    impl Stage3OcrCancellationProbe for CancelAfterStartProbe {
        fn cancellation_state(&self) -> Stage3OcrCancellationState {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Stage3OcrCancellationState::Continue
            } else {
                Stage3OcrCancellationState::Cancel
            }
        }
    }

    #[test]
    fn workbench_host_cancels_running_task_when_control_probe_requests_cancel() {
        let (root, image) = controlled_image();
        let cancel_calls = Arc::new(AtomicUsize::new(0));
        let port = FakeWorkbenchOcrPort {
            catalog_calls: Arc::new(AtomicUsize::new(0)),
            execute_calls: Arc::new(AtomicUsize::new(0)),
            cancel_calls: Arc::clone(&cancel_calls),
            start_running: true,
            catalog_pp_reason_code: None,
            start_failure_code: None,
            task: Arc::new(Mutex::new(None)),
            ..Default::default()
        };
        let host = WorkbenchStage3OcrHost::new(
            port,
            TraceContext {
                trace_id: "3".repeat(32),
                span_id: "4".repeat(16),
                parent_span_id: None,
            },
        )
        .with_cancellation_probe(Arc::new(CancelAfterStartProbe {
            calls: AtomicUsize::new(0),
        }));
        let service = Stage3OcrExperimentService::new(host, root);

        let error = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-workbench-cancel-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect_err("database cancellation must interrupt Workbench OCR");

        assert_eq!(error.code(), "resource.stage3.knowledge_cancelled");
        assert_eq!(cancel_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn workbench_chat_forward_accepts_explicit_ocr_models_through_the_full_adapter() {
        for engine in [
            Stage3OcrExperimentEngine::PpOcrV5MobileCpu,
            Stage3OcrExperimentEngine::DeepSeekOcrGpu,
        ] {
            let result = execute_fixture_host(
                WorkbenchStage3OcrHost::new(
                    FakeWorkbenchOcrPort {
                        task_transform: Some(freeze_chat_forward),
                        ..Default::default()
                    },
                    fixture_trace(),
                ),
                engine,
            )
            .expect("frozen chat route replaces the requested OCR engine");
            assert_eq!(result.engine_id, "vision-model");
            assert_eq!(
                result.model_revision.as_deref(),
                Some("f".repeat(64).as_str())
            );
            assert!(result.model_digest_sha256.is_none());
        }
    }

    fn fixture_trace() -> TraceContext {
        TraceContext {
            trace_id: "7".repeat(32),
            span_id: "8".repeat(16),
            parent_span_id: None,
        }
    }

    fn freeze_chat_forward(task: &mut LlmWorkbenchOcrTaskSnapshot) {
        task.execution_kind = LlmWorkbenchOcrExecutionKind::ChatForward;
        task.model_id = "vision-model".to_owned();
        task.frozen_execution = None;
        task.frozen_chat_route = Some(LlmWorkbenchOcrFrozenChatRoute {
            channel_id: "vision-channel".to_owned(),
            model_id: task.model_id.clone(),
            definition_fingerprint: "f".repeat(64),
        });
    }

    fn execute_fixture_host(
        host: impl Stage3OcrHostPort,
        engine: Stage3OcrExperimentEngine,
    ) -> Result<ResourceStage3OcrResult, Stage3OcrExperimentError> {
        let (root, image) = controlled_image();
        Stage3OcrExperimentService::new(host, root).execute(
            &Stage3OcrExperimentRequest {
                experiment_id: "experiment-execution-fence".to_owned(),
                engine: Some(engine),
                input_path: image,
                continuation_hint: None,
                limits: Stage3OcrExperimentLimits::default(),
            },
            10,
        )
    }

    #[test]
    fn workbench_adapter_keeps_local_engine_and_result_identity_fences() {
        let wrong_task_engine = execute_fixture_host(
            WorkbenchStage3OcrHost::new(
                FakeWorkbenchOcrPort {
                    task_transform: Some(|task| {
                        task.model_id = STAGE3_DEEPSEEK_OCR_NVIDIA_GPU_ENGINE_ID.to_owned();
                    }),
                    ..Default::default()
                },
                fixture_trace(),
            ),
            Stage3OcrExperimentEngine::PpOcrV5MobileCpu,
        )
        .expect_err("local OCR must still use the requested engine");
        assert_eq!(
            wrong_task_engine.code(),
            "resource.stage3.ocr.workbench_task_fence_mismatch"
        );

        let corruptions: [fn(&mut LlmWorkbenchOcrExecutionResult); 6] = [
            |result| result.model_id = "foreign-model".to_owned(),
            |result| result.model_revision = Some("9".repeat(64)),
            |result| {
                result.source_sha256 = "9".repeat(64);
                for page in &mut result.pages {
                    page.source_sha256 = result.source_sha256.clone();
                }
            },
            |result| result.model_digest_sha256 = Some("9".repeat(64)),
            |result| result.dependency_digest_sha256 = Some("9".repeat(64)),
            |result| result.resource_limit_enforced = Some(false),
        ];
        for chat_forward in [false, true] {
            for corrupt in corruptions {
                let error = execute_fixture_host(
                    WorkbenchStage3OcrHost::new(
                        FakeWorkbenchOcrPort {
                            task_transform: chat_forward.then_some(freeze_chat_forward),
                            result_transform: Some(corrupt),
                            ..Default::default()
                        },
                        fixture_trace(),
                    ),
                    Stage3OcrExperimentEngine::PpOcrV5MobileCpu,
                )
                .expect_err("delegated execution must preserve its frozen identity and digest");
                assert!(matches!(
                    error.kind(),
                    Stage3OcrExperimentErrorKind::Integrity
                        | Stage3OcrExperimentErrorKind::InvalidResponse
                ));
            }
        }
    }

    #[test]
    fn workbench_local_execution_cannot_omit_hard_memory_evidence() {
        let error = execute_fixture_host(
            WorkbenchStage3OcrHost::new(
                FakeWorkbenchOcrPort {
                    result_transform: Some(|result| result.resource_limit_enforced = None),
                    ..Default::default()
                },
                fixture_trace(),
            ),
            Stage3OcrExperimentEngine::PpOcrV5MobileCpu,
        )
        .expect_err("local OCR must retain hard memory evidence");
        assert_eq!(error.code(), "resource.stage3.ocr.workbench_result_invalid");
    }

    #[test]
    fn local_worker_cannot_replace_the_explicit_engine() {
        let mut host = FakeHost::new(ResourceStage3OcrAvailability::Available);
        host.result_transform = Some(|result| {
            result.engine_id = STAGE3_DEEPSEEK_OCR_NVIDIA_GPU_ENGINE_ID.to_owned();
            result.output_sha256 =
                result_output_sha256(result).expect("self-consistent foreign result");
        });
        let error = execute_fixture_host(host, Stage3OcrExperimentEngine::PpOcrV5MobileCpu)
            .expect_err("non-Workbench worker must not choose a different engine");
        assert_eq!(error.code(), "resource.stage3.ocr.result_fence_mismatch");
    }

    #[test]
    fn chat_forward_result_is_fenced_to_the_frozen_workbench_route() {
        let fingerprint = "f".repeat(64);
        let invocation = Stage3OcrWorkerInvocation {
            protocol: "yichen.resource-stage3-ocr-worker.v1",
            operation: "execute",
            engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
            experiment_id: "experiment-chat-forward".to_owned(),
            input_path: PathBuf::from("C:\\controlled\\page.png"),
            source_sha256: "a".repeat(64),
            config_sha256: "b".repeat(64),
            continuation_hint: Some("上页末尾".to_owned()),
            timeout_ms: 120_000,
            max_input_bytes: STAGE3_OCR_DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes: STAGE3_OCR_DEFAULT_MAX_OUTPUT_BYTES,
            max_rss_bytes: STAGE3_OCR_DEFAULT_MAX_RSS_BYTES,
        };
        let task = LlmWorkbenchOcrTaskSnapshot {
            protocol: LLM_WORKBENCH_OCR_PROTOCOL.to_owned(),
            task_id: "task-chat-forward".to_owned(),
            request_id: invocation.experiment_id.clone(),
            state: LlmWorkbenchOcrTaskState::Succeeded,
            revision: 2,
            model_id: "chat-model".to_owned(),
            source_sha256: invocation.source_sha256.clone(),
            source_size_bytes: 10,
            execution_kind: LlmWorkbenchOcrExecutionKind::ChatForward,
            frozen_execution: None,
            frozen_chat_route: Some(LlmWorkbenchOcrFrozenChatRoute {
                channel_id: "remote-channel".to_owned(),
                model_id: "chat-model".to_owned(),
                definition_fingerprint: fingerprint.clone(),
            }),
            attempt_count: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
            started_at_unix_ms: Some(1),
            completed_at_unix_ms: Some(2),
            cancel_requested: false,
            resources_released: true,
            error_code: None,
            result_available: true,
        };
        let mut result = LlmWorkbenchOcrExecutionResult {
            request_id: invocation.experiment_id.clone(),
            source_sha256: invocation.source_sha256.clone(),
            model_id: "chat-model".to_owned(),
            execution_kind: LlmWorkbenchOcrExecutionKind::ChatForward,
            engine_version: "workbench-chat-forward.v1".to_owned(),
            model_revision: Some(fingerprint),
            model_digest_sha256: None,
            dependency_digest_sha256: None,
            pages: vec![LlmWorkbenchOcrPage {
                page_index: 0,
                width: 10,
                height: 10,
                source_sha256: invocation.source_sha256.clone(),
                text: "fixture".to_owned(),
                regions: vec![],
                warnings: vec!["llm.workbench.ocr.chat_forward".to_owned()],
            }],
            wall_time_ms: 1,
            peak_rss_bytes: None,
            resource_limit_enforced: None,
        };

        validate_workbench_result(&result, &task, &invocation)
            .expect("valid frozen chat route result");
        result.model_revision = Some("e".repeat(64));
        let error = validate_workbench_result(&result, &task, &invocation)
            .expect_err("drifted chat route must be rejected");
        assert_eq!(error.kind(), Stage3OcrExperimentErrorKind::Integrity);
    }

    #[test]
    fn unavailable_dependency_fails_before_execution() {
        let (root, image) = controlled_image();
        let host = FakeHost::new(ResourceStage3OcrAvailability::Unavailable);
        let service = Stage3OcrExperimentService::new(host, root);
        let error = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect_err("unavailable");
        assert_eq!(error.kind(), Stage3OcrExperimentErrorKind::Unavailable);
    }

    #[test]
    fn path_outside_controlled_root_is_rejected() {
        let (root, _) = controlled_image();
        let outside = std::env::temp_dir().join("yichen-stage3-ocr-outside.png");
        fs::write(&outside, b"outside").expect("write outside input");
        let host = FakeHost::new(ResourceStage3OcrAvailability::Available);
        let service = Stage3OcrExperimentService::new(host, root);
        let error = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: outside,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect_err("outside root");
        assert_eq!(
            error.code(),
            "resource.stage3.ocr.input_outside_controlled_root"
        );
    }

    #[test]
    fn invalid_limits_are_rejected() {
        let (root, image) = controlled_image();
        let service = Stage3OcrExperimentService::new(
            FakeHost::new(ResourceStage3OcrAvailability::Available),
            root,
        );
        let error = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits {
                        timeout: Duration::ZERO,
                        ..Stage3OcrExperimentLimits::default()
                    },
                },
                10,
            )
            .expect_err("invalid limits");
        assert_eq!(error.code(), "resource.stage3.ocr.limits_invalid");
    }

    #[test]
    fn host_timeout_is_preserved() {
        let (root, image) = controlled_image();
        let host = FakeHost {
            availability: ResourceStage3OcrAvailability::Available,
            execute_count: AtomicUsize::new(0),
            execution_error: Some(Stage3OcrExperimentError::new(
                Stage3OcrExperimentErrorKind::TimedOut,
                "resource.stage3.ocr.worker_timed_out",
                "deadline",
            )),
            result_transform: None,
        };
        let service = Stage3OcrExperimentService::new(host, root);
        let error = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect_err("timeout");
        assert_eq!(error.kind(), Stage3OcrExperimentErrorKind::TimedOut);
        assert_eq!(error.code(), "resource.stage3.ocr.worker_timed_out");
    }

    #[test]
    fn successful_result_is_ephemeral_and_fenced() {
        let (root, image) = controlled_image();
        let service = Stage3OcrExperimentService::new(
            FakeHost::new(ResourceStage3OcrAvailability::Available),
            root,
        );
        let result = service
            .execute(
                &Stage3OcrExperimentRequest {
                    experiment_id: "experiment-1".to_owned(),
                    engine: Some(Stage3OcrExperimentEngine::PpOcrV5MobileCpu),
                    input_path: image,
                    continuation_hint: None,
                    limits: Stage3OcrExperimentLimits::default(),
                },
                10,
            )
            .expect("experiment result");
        result.validate().expect("valid public contract");
        assert_eq!(result.engine_id, STAGE3_PP_OCRV5_MOBILE_CPU_ENGINE_ID);
    }
}
