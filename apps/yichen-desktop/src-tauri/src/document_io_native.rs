//! Trusted-main-window bridge for the shared, in-memory document converter.
//! It grants no file access and retains no export artifact or instance data.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{Manager, WebviewWindow};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_document_native::{
    DOCUMENT_PDF_MAX_PAGES, DocumentMaterialError, DocumentMaterialWorker, DocumentPdfPageImage,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::{ipc, standard_tasks};

pub(crate) const DOCUMENT_IO_EXPORT_PDF_PAGES_COMMAND: &str = "document_io.export_pdf_pages";
const CONTRACT_VERSION: u16 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentPdfComponentScope {
    pub component_id: String,
    pub instance_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentPdfPagesRequest {
    pub contract_version: u16,
    pub component_scope: Option<DocumentPdfComponentScope>,
    pub pages: Vec<DocumentPdfPageImage>,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentPdfPagesResult {
    pub contract_version: u16,
    pub pdf_base64: String,
    pub byte_length: u32,
    pub page_count: u32,
}

pub(crate) struct DesktopDocumentIoNativeState {
    worker: DocumentMaterialWorker,
    export_busy: Arc<AtomicBool>,
}

impl DesktopDocumentIoNativeState {
    pub(crate) fn new(sidecar_runtime_root: PathBuf, ocr_runtime_root: PathBuf) -> Self {
        Self {
            worker: DocumentMaterialWorker::new(
                sidecar_runtime_root.join("llm-workbench-sidecar.exe"),
                ocr_runtime_root,
            ),
            export_busy: Arc::new(AtomicBool::new(false)),
        }
    }

    fn try_begin_export(&self) -> Result<ExportLease, &'static str> {
        self.export_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "document_io.busy")?;
        Ok(ExportLease(Arc::clone(&self.export_busy)))
    }
}

struct ExportLease(Arc<AtomicBool>);

impl Drop for ExportLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn require_surface(window: &WebviewWindow) -> Result<(), &'static str> {
    standard_tasks::require_local_owner_surface(
        window.label(),
        &window
            .url()
            .map_err(|_| "document_io.local_owner_surface_required")?,
    )
    .map_err(|_| "document_io.local_owner_surface_required")
}

fn authorize_component_export(
    components: &DesktopComponentState,
    component_scope: Option<&DocumentPdfComponentScope>,
    person_id: &str,
) -> Result<(), &'static str> {
    if let Some(scope) = component_scope {
        components
            .with_authorized_standard_tool_scope(
                &scope.component_id,
                &scope.instance_id,
                person_id,
                "yichen.document_io",
                &["document.export"],
                || Ok(()),
            )
            .map_err(|_| "component.standard_tool_scope_denied")?;
    }
    Ok(())
}

fn require_current_scope(
    window: &WebviewWindow,
    admitted: &AuthenticatedInterconnectScope,
    component_scope: Option<&DocumentPdfComponentScope>,
) -> Result<(), &'static str> {
    require_surface(window)?;
    let app = window.app_handle();
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(admitted)
        .map_err(|_| "document_io.scope_changed")?;
    authorize_component_export(
        &app.state::<DesktopComponentState>(),
        component_scope,
        &admitted.native.owner_person_id,
    )
}

fn conversion_error(error: DocumentMaterialError) -> &'static str {
    match error.code() {
        "document.pdf.invalid_request" => "document.pdf.invalid_request",
        "document.pdf.invalid_page" => "document.pdf.invalid_page",
        "document.pdf.input_too_large" => "document.pdf.input_too_large",
        "document.pdf.output_too_large" => "document.pdf.output_too_large",
        "document.pdf.runtime_unavailable" => "document.pdf.runtime_unavailable",
        "document.pdf.response_invalid" => "document.pdf.response_invalid",
        "document.pdf.timed_out" => "document.pdf.timed_out",
        "document_io.scope_changed" => "document_io.scope_changed",
        "document_io.local_owner_surface_required" => "document_io.local_owner_surface_required",
        "component.standard_tool_scope_denied" => "component.standard_tool_scope_denied",
        _ => "document.pdf.conversion_failed",
    }
}

#[tauri::command]
pub(crate) async fn document_io_export_pdf_pages(
    window: WebviewWindow,
    request: CommandEnvelope<DocumentPdfPagesRequest>,
) -> Result<CommandResponseEnvelope<DocumentPdfPagesResult>, &'static str> {
    require_surface(&window)?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != DOCUMENT_IO_EXPORT_PDF_PAGES_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    if request.payload.contract_version != CONTRACT_VERSION {
        return Err("document_io.contract_version_unsupported");
    }
    if request.payload.pages.is_empty() || request.payload.pages.len() > DOCUMENT_PDF_MAX_PAGES {
        return Err("document.pdf.invalid_request");
    }
    let app = window.app_handle().clone();
    let admitted = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let component_scope = request.payload.component_scope.clone();
    require_current_scope(&window, &admitted, component_scope.as_ref())?;
    // Acquire before dispatch: concurrent calls are rejected, not queued on
    // the blocking executor or behind an unbounded conversion backlog.
    let lease = app
        .state::<DesktopDocumentIoNativeState>()
        .try_begin_export()?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let worker_window = window.clone();
    let worker_scope = admitted.clone();
    let worker_component_scope = component_scope.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _lease = lease;
        require_current_scope(
            &worker_window,
            &worker_scope,
            worker_component_scope.as_ref(),
        )?;
        let state = app.state::<DesktopDocumentIoNativeState>();
        let pdf = state
            .worker
            .export_pdf_pages_controlled(&request.payload.pages, || {
                require_current_scope(
                    &worker_window,
                    &worker_scope,
                    worker_component_scope.as_ref(),
                )
                .map_err(str::to_owned)
            })
            .map_err(conversion_error)?;
        require_current_scope(
            &worker_window,
            &worker_scope,
            worker_component_scope.as_ref(),
        )?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            DocumentPdfPagesResult {
                contract_version: CONTRACT_VERSION,
                pdf_base64: pdf.pdf_base64,
                byte_length: pdf.byte_length,
                page_count: pdf.page_count,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "document.pdf.conversion_failed")??;
    require_current_scope(&window, &admitted, component_scope.as_ref())?;
    Ok(result)
}

#[cfg(test)]
#[path = "document_io_native_tests.rs"]
mod tests;
