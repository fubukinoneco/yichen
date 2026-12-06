//! Authenticated native original-file bridge. No command accepts host paths.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, FileReferenceCapability, FileReferenceKind, FileReferenceRootKind,
    NotebookSourceCloseRequest, NotebookSourceCloseResult, NotebookSourceFailure,
    NotebookSourceOpenRequest, NotebookSourceOpenResult, NotebookSourceReadRequest,
    NotebookSourceReadResult, NotebookSourceSaveBeginRequest, NotebookSourceSaveChunkRequest,
    NotebookSourceSaveCommitRequest, NotebookSourceSaveReceipt, NotebookSourceSaveStatusRequest,
    Retryability,
};
use yichen_files::{
    ControlledFileRegistry, FileAccessScope, FileError, FileErrorKind,
    source_session::{SourceCommitGate, SourceSessionAuthority, SourceSessionService},
};

use crate::{
    auth::{AuthenticatedInterconnectScope, DesktopIdentityState},
    file_picker::DesktopFilePickerState,
    ipc,
};

pub const PREPARE_SELECTED_COMMAND: &str = "notebook.source_prepare_selected";
pub const OPEN_COMMAND: &str = "notebook.source_open";
pub const READ_COMMAND: &str = "notebook.source_read";
pub const SAVE_BEGIN_COMMAND: &str = "notebook.source_save_begin";
pub const SAVE_CHUNK_COMMAND: &str = "notebook.source_save_chunk";
pub const SAVE_COMMIT_COMMAND: &str = "notebook.source_save_commit";
pub const SAVE_STATUS_COMMAND: &str = "notebook.source_save_status";
pub const CLOSE_COMMAND: &str = "notebook.source_close";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotebookSourcePrepareSelectedRequest {
    read_reference_id: String,
    edit_intent: bool,
}

#[derive(Debug, Serialize)]
pub struct NotebookSourcePrepareSelectedResult {
    read_reference_id: String,
    write_reference_id: Option<String>,
    display_name: String,
}

// Keep a newly issued Write reference owned by this command until the response
// succeeds. The picker's Read reference always remains the caller's responsibility.
struct SelectedWriteReference {
    registry: Arc<ControlledFileRegistry>,
    reference_id: Mutex<Option<SelectedWriteOwnership>>,
}

struct SelectedWriteOwnership {
    reference_id: String,
    binding: Option<NativeSelectedWriteBinding>,
}

struct NativeSelectedWriteBinding {
    app: AppHandle,
    person_id: String,
    epoch: String,
}

impl SelectedWriteReference {
    fn new(registry: Arc<ControlledFileRegistry>) -> Self {
        Self {
            registry,
            reference_id: Mutex::new(None),
        }
    }

    fn register(
        &self,
        scope: &FileAccessScope,
        path: &Path,
        now: u64,
        expires_at: u64,
    ) -> Result<String, NotebookSourceFailure> {
        let mut owned = self
            .reference_id
            .lock()
            .map_err(|_| NotebookSourceFailure::IoUnavailable)?;
        if owned.is_some() {
            return Err(NotebookSourceFailure::InvalidRequest);
        }
        let reference = self
            .registry
            .register_user_save_target(scope.clone(), path, now, expires_at)
            .map_err(selected_reference_failure)?;
        *owned = Some(SelectedWriteOwnership {
            reference_id: reference.reference_id.clone(),
            binding: None,
        });
        // The selected file may disappear between metadata and registration.
        // This route must never turn that race into permission to create a file.
        if reference.kind != FileReferenceKind::File
            || reference.root_kind != FileReferenceRootKind::UserSelection
            || reference.expires_at_unix_ms != Some(expires_at)
            || !reference
                .capabilities
                .contains(&FileReferenceCapability::Write)
            || reference
                .capabilities
                .contains(&FileReferenceCapability::Create)
        {
            return Err(NotebookSourceFailure::SourceChanged);
        }
        Ok(reference.reference_id)
    }

    fn bind_native(
        &self,
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        read_reference_id: &str,
        now: u64,
    ) -> Result<(), NotebookSourceFailure> {
        let mut owned = self
            .reference_id
            .lock()
            .map_err(|_| NotebookSourceFailure::IoUnavailable)?;
        let write = owned
            .as_mut()
            .ok_or(NotebookSourceFailure::InvalidRequest)?;
        write.binding = Some(NativeSelectedWriteBinding {
            app: app.clone(),
            person_id: scope.native.owner_person_id.clone(),
            epoch: scope.epoch.clone(),
        });
        app.state::<DesktopFilePickerState>()
            .bind_derived_native_write_reference(
                read_reference_id,
                &write.reference_id,
                &scope.native.owner_person_id,
                &scope.epoch,
                now,
            )
            .map_err(|code| match code {
                "file_picker.reference_scope_mismatch" => NotebookSourceFailure::PermissionDenied,
                "file_picker.reference_binding_invalid" | "file_picker.reference_invalid" => {
                    NotebookSourceFailure::SourceChanged
                }
                "file_picker.capacity_reached" => NotebookSourceFailure::LimitExceeded,
                _ => NotebookSourceFailure::IoUnavailable,
            })
    }

    fn transfer(&self) -> Result<(), &'static str> {
        self.reference_id
            .lock()
            .map_err(|_| "notebook.source_state_unavailable")?
            .take();
        Ok(())
    }
}

impl Drop for SelectedWriteReference {
    fn drop(&mut self) {
        let owned = self
            .reference_id
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(write) = owned.take() {
            let released = write.binding.is_some_and(|binding| {
                binding
                    .app
                    .state::<DesktopFilePickerState>()
                    .release_bound_native_reference(
                        &write.reference_id,
                        &binding.person_id,
                        &binding.epoch,
                    )
                    .is_ok_and(|released| released)
            });
            if !released {
                let _ = self.registry.revoke_reference(&write.reference_id);
            }
        }
    }
}

fn prepare_selected_source(
    write: &SelectedWriteReference,
    scope: &FileAccessScope,
    request: NotebookSourcePrepareSelectedRequest,
    now: u64,
    resolve_selected: impl FnOnce(&str) -> Result<PathBuf, NotebookSourceFailure>,
    check_scope: impl FnOnce() -> Result<(), NotebookSourceFailure>,
) -> Result<NotebookSourcePrepareSelectedResult, NotebookSourceFailure> {
    NotebookSourceOpenRequest {
        read_reference_id: request.read_reference_id.clone(),
        write_reference_id: None,
    }
    .validate()
    .map_err(|_| NotebookSourceFailure::InvalidRequest)?;
    let reference = write
        .registry
        .refresh_existing(&request.read_reference_id, scope, now)
        .map_err(selected_reference_failure)?;
    if reference.kind != FileReferenceKind::File
        || reference.root_kind != FileReferenceRootKind::UserSelection
        || reference.capabilities != [FileReferenceCapability::Read]
    {
        return Err(NotebookSourceFailure::PermissionDenied);
    }
    let expires_at = reference
        .expires_at_unix_ms
        .ok_or(NotebookSourceFailure::PermissionDenied)?;
    let path = resolve_selected(&request.read_reference_id)?;
    let metadata = path.metadata().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => NotebookSourceFailure::SourceChanged,
        std::io::ErrorKind::PermissionDenied => NotebookSourceFailure::PermissionDenied,
        _ => NotebookSourceFailure::IoUnavailable,
    })?;
    if !metadata.is_file() {
        return Err(NotebookSourceFailure::SourceChanged);
    }
    let write_reference_id = if request.edit_intent && !metadata.permissions().readonly() {
        Some(write.register(scope, &path, now, expires_at)?)
    } else {
        None
    };
    check_scope()?;
    Ok(NotebookSourcePrepareSelectedResult {
        read_reference_id: reference.reference_id,
        write_reference_id,
        display_name: reference.display_name,
    })
}

fn selected_reference_failure(error: FileError) -> NotebookSourceFailure {
    match error.kind() {
        FileErrorKind::ReferenceExpired => NotebookSourceFailure::ReferenceExpired,
        FileErrorKind::ReferenceNotFound | FileErrorKind::RootNotFound => {
            NotebookSourceFailure::NotFound
        }
        FileErrorKind::ScopeMismatch | FileErrorKind::AccessDenied => {
            NotebookSourceFailure::PermissionDenied
        }
        FileErrorKind::PathNotFound
        | FileErrorKind::KindChanged
        | FileErrorKind::PathAlreadyExists
        | FileErrorKind::PathEscapesRoot => NotebookSourceFailure::SourceChanged,
        FileErrorKind::RootCapacityReached | FileErrorKind::ReferenceCapacityReached => {
            NotebookSourceFailure::LimitExceeded
        }
        _ => NotebookSourceFailure::IoUnavailable,
    }
}

fn resolve_selected_source(
    picker: &DesktopFilePickerState,
    person_id: &str,
    epoch: &str,
    reference_id: &str,
    now: u64,
) -> Result<PathBuf, NotebookSourceFailure> {
    picker
        .resolve_native_transfer_selection(
            person_id,
            epoch,
            reference_id,
            FileReferenceKind::File,
            now,
        )
        .map_err(|code| match code {
            "file_picker.reference_scope_mismatch" | "file_picker.selection_invalid" => {
                NotebookSourceFailure::PermissionDenied
            }
            "file_picker.read_unavailable" => NotebookSourceFailure::SourceChanged,
            _ => NotebookSourceFailure::IoUnavailable,
        })
}

#[derive(Default)]
pub struct DesktopNotebookSourceState {
    services: Mutex<HashMap<String, Arc<SourceSessionService>>>,
}
impl DesktopNotebookSourceState {
    fn service(
        &self,
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<Arc<SourceSessionService>, &'static str> {
        let key = format!(
            "{}:{}",
            scope.native.owner_person_id, scope.native.personal_workspace_id
        );
        let mut services = self
            .services
            .lock()
            .map_err(|_| "notebook.source_state_unavailable")?;
        if let Some(service) = services.get(&key) {
            return Ok(Arc::clone(service));
        }
        let service = Arc::new(
            SourceSessionService::new(
                app.state::<DesktopFilePickerState>().registry(),
                scope.profile.paths().personal_workspace_directory(),
            )
            .map_err(failure_code)?,
        );
        services.insert(key, Arc::clone(&service));
        Ok(service)
    }
    /// Authentication teardown drops read leases and unpublished staging handles.
    /// Durable receipts/unknown markers remain; this never deletes user files.
    pub fn clear(&self) -> Result<(), &'static str> {
        self.services
            .lock()
            .map_err(|_| "notebook.source_state_unavailable")?
            .clear();
        Ok(())
    }
    pub(crate) fn validate_opened_binding(
        &self,
        scope: &AuthenticatedInterconnectScope,
        session_id: &str,
        read_reference_id: &str,
        write_reference_id: Option<&str>,
    ) -> Result<NotebookSourceOpenResult, &'static str> {
        let key = format!(
            "{}:{}",
            scope.native.owner_person_id, scope.native.personal_workspace_id
        );
        let service = self
            .services
            .lock()
            .map_err(|_| "notebook.source_state_unavailable")?
            .get(&key)
            .cloned()
            .ok_or("notebook.source_not_found")?;
        service
            .validate_opened_binding(
                &authority(scope)?,
                session_id,
                &NotebookSourceOpenRequest {
                    read_reference_id: read_reference_id.into(),
                    write_reference_id: write_reference_id.map(str::to_owned),
                },
                ipc::unix_time_ms()?,
            )
            .map_err(failure_code)
    }
}

struct NativeCommitGate<'a> {
    identity: &'a DesktopIdentityState,
    scope: &'a AuthenticatedInterconnectScope,
}
impl SourceCommitGate for NativeCommitGate<'_> {
    fn run(
        &mut self,
        effect: &mut dyn FnMut() -> Result<(), NotebookSourceFailure>,
    ) -> Result<(), NotebookSourceFailure> {
        let _guard = self
            .identity
            .enter_interconnect_commit(self.scope)
            .map_err(|_| NotebookSourceFailure::PermissionDenied)?;
        effect()
    }
}
fn authority(
    scope: &AuthenticatedInterconnectScope,
) -> Result<SourceSessionAuthority, &'static str> {
    let files = FileAccessScope::new(scope.native.owner_person_id.clone(), None)
        .map_err(|_| "notebook.source_permission_denied")?;
    SourceSessionAuthority::new(
        files,
        scope.native.personal_workspace_id.clone(),
        scope.epoch.clone(),
    )
    .map_err(failure_code)
}

async fn run<P, R>(
    app: AppHandle,
    request: CommandEnvelope<P>,
    command: &'static str,
    action: impl FnOnce(
        &SourceSessionService,
        &SourceSessionAuthority,
        &AppHandle,
        &AuthenticatedInterconnectScope,
        P,
    ) -> Result<R, NotebookSourceFailure>
    + Send
    + 'static,
) -> Result<CommandResponseEnvelope<R>, &'static str>
where
    P: Send + 'static,
    R: Send + 'static,
{
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let authority = authority(&scope)?;
    let service = app
        .state::<DesktopNotebookSourceState>()
        .service(&app, &scope)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let command_id = request.command_id;
    let result = tauri::async_runtime::spawn_blocking(move || {
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)
            .map_err(|_| NotebookSourceFailure::PermissionDenied)?;
        action(&service, &authority, &app, &scope, request.payload)
    })
    .await
    .map_err(|_| "notebook.source_worker_unavailable")?;
    match result {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(failure) => {
            let code = failure_code(failure);
            let category = match failure {
                NotebookSourceFailure::PermissionDenied
                | NotebookSourceFailure::ReferenceExpired => ErrorCategory::Authorization,
                NotebookSourceFailure::SourceChanged | NotebookSourceFailure::OperationConflict => {
                    ErrorCategory::Conflict
                }
                NotebookSourceFailure::InvalidRequest
                | NotebookSourceFailure::LimitExceeded
                | NotebookSourceFailure::IntegrityMismatch => ErrorCategory::Validation,
                _ => ErrorCategory::Internal,
            };
            let retryability = if category.permits(Retryability::AfterCondition) {
                Retryability::AfterCondition
            } else {
                Retryability::Manual
            };
            let error = ErrorEnvelope::new(
                code,
                category,
                format!("error.{code}"),
                retryability,
                ErrorSeverity::Warning,
                trace.trace_id.clone(),
            )
            .map_err(|_| "desktop.error_envelope_unavailable")?;
            CommandResponseEnvelope::failed(trace, command_id, error)
                .map_err(|_| "desktop.response_envelope_unavailable")
        }
    }
}

#[tauri::command]
pub async fn notebook_source_prepare_selected(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourcePrepareSelectedRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourcePrepareSelectedResult>, &'static str> {
    let pending_write = Arc::new(SelectedWriteReference::new(
        app.state::<DesktopFilePickerState>().registry(),
    ));
    let worker_write = Arc::clone(&pending_write);
    let response = run(
        app,
        request,
        PREPARE_SELECTED_COMMAND,
        move |_, _, app, scope, request| {
            let files = FileAccessScope::new(scope.native.owner_person_id.clone(), None)
                .map_err(|_| NotebookSourceFailure::PermissionDenied)?;
            let now = ipc::unix_time_ms().map_err(|_| NotebookSourceFailure::IoUnavailable)?;
            let picker = app.state::<DesktopFilePickerState>();
            let prepared = prepare_selected_source(
                &worker_write,
                &files,
                request,
                now,
                |reference_id| {
                    resolve_selected_source(
                        &picker,
                        &scope.native.owner_person_id,
                        &scope.epoch,
                        reference_id,
                        now,
                    )
                },
                || {
                    app.state::<DesktopIdentityState>()
                        .check_interconnect_scope(scope)
                        .map_err(|_| NotebookSourceFailure::PermissionDenied)
                },
            )?;
            if prepared.write_reference_id.is_some() {
                worker_write.bind_native(app, scope, &prepared.read_reference_id, now)?;
            }
            app.state::<DesktopIdentityState>()
                .check_interconnect_scope(scope)
                .map_err(|_| NotebookSourceFailure::PermissionDenied)?;
            Ok(prepared)
        },
    )
    .await;
    if matches!(
        &response,
        Ok(CommandResponseEnvelope {
            outcome: CommandOutcome::Succeeded { .. },
            ..
        })
    ) {
        pending_write.transfer()?;
    }
    response
}

#[tauri::command]
pub async fn notebook_source_open(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceOpenRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceOpenResult>, &'static str> {
    run(
        app,
        request,
        OPEN_COMMAND,
        |service, authority, app, scope, request| {
            let result = service.open(
                authority,
                &request,
                ipc::unix_time_ms().map_err(|_| NotebookSourceFailure::IoUnavailable)?,
            )?;
            if app
                .state::<DesktopIdentityState>()
                .check_interconnect_scope(scope)
                .is_err()
            {
                let _ = service.close(
                    authority,
                    &NotebookSourceCloseRequest {
                        session_id: result.session_id,
                    },
                );
                return Err(NotebookSourceFailure::PermissionDenied);
            }
            Ok(result)
        },
    )
    .await
}
#[tauri::command]
pub async fn notebook_source_read(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceReadRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceReadResult>, &'static str> {
    run(
        app,
        request,
        READ_COMMAND,
        |service, authority, app, scope, request| {
            let result = service.read(
                authority,
                &request,
                ipc::unix_time_ms().map_err(|_| NotebookSourceFailure::IoUnavailable)?,
            )?;
            app.state::<DesktopIdentityState>()
                .check_interconnect_scope(scope)
                .map_err(|_| NotebookSourceFailure::PermissionDenied)?;
            Ok(result)
        },
    )
    .await
}
#[tauri::command]
pub async fn notebook_source_save_begin(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceSaveBeginRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceSaveReceipt>, &'static str> {
    run(
        app,
        request,
        SAVE_BEGIN_COMMAND,
        |service, authority, _, _, request| {
            service.save_begin(
                authority,
                &request,
                ipc::unix_time_ms().map_err(|_| NotebookSourceFailure::IoUnavailable)?,
            )
        },
    )
    .await
}
#[tauri::command]
pub async fn notebook_source_save_chunk(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceSaveChunkRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceSaveReceipt>, &'static str> {
    run(
        app,
        request,
        SAVE_CHUNK_COMMAND,
        |service, authority, _, _, request| {
            service.save_chunk(
                authority,
                &request,
                ipc::unix_time_ms().map_err(|_| NotebookSourceFailure::IoUnavailable)?,
            )
        },
    )
    .await
}
#[tauri::command]
pub async fn notebook_source_save_commit(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceSaveCommitRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceSaveReceipt>, &'static str> {
    run(
        app,
        request,
        SAVE_COMMIT_COMMAND,
        |service, authority, app, scope, request| {
            let identity = app.state::<DesktopIdentityState>();
            service.save_commit(
                authority,
                &request,
                &mut NativeCommitGate {
                    identity: &identity,
                    scope,
                },
            )
        },
    )
    .await
}
#[tauri::command]
pub async fn notebook_source_save_status(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceSaveStatusRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceSaveReceipt>, &'static str> {
    run(
        app,
        request,
        SAVE_STATUS_COMMAND,
        |service, authority, _, _, request| service.save_status(authority, &request),
    )
    .await
}
#[tauri::command]
pub async fn notebook_source_close(
    app: AppHandle,
    request: CommandEnvelope<NotebookSourceCloseRequest>,
) -> Result<CommandResponseEnvelope<NotebookSourceCloseResult>, &'static str> {
    run(
        app,
        request,
        CLOSE_COMMAND,
        |service, authority, _, _, request| service.close(authority, &request),
    )
    .await
}

fn failure_code(failure: NotebookSourceFailure) -> &'static str {
    match failure {
        NotebookSourceFailure::InvalidRequest => "notebook.source_invalid_request",
        NotebookSourceFailure::SourceChanged => "notebook.source_changed",
        NotebookSourceFailure::PermissionDenied => "notebook.source_permission_denied",
        NotebookSourceFailure::ReferenceExpired => "notebook.source_reference_expired",
        NotebookSourceFailure::NotFound => "notebook.source_not_found",
        NotebookSourceFailure::LimitExceeded => "notebook.source_limit_exceeded",
        NotebookSourceFailure::UnsupportedPlatform => "notebook.source_unsupported_platform",
        NotebookSourceFailure::WriteProtectionUnavailable => {
            "notebook.source_write_protection_unavailable"
        }
        NotebookSourceFailure::IoUnavailable => "notebook.source_io_unavailable",
        NotebookSourceFailure::OperationConflict => "notebook.source_operation_conflict",
        NotebookSourceFailure::SessionClosed => "notebook.source_session_closed",
        NotebookSourceFailure::IntegrityMismatch => "notebook.source_integrity_mismatch",
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use yichen_contracts::{
        NOTEBOOK_SOURCE_CHUNK_MAX_BYTES, NotebookSourceSaveState, SystemFilePickerComponentScope,
        SystemFilePickerMode, SystemFilePickerRegisterRequest, SystemFilePickerRequest,
    };
    use yichen_files::{AllowedRootAccess, FileReferenceLifetime, TrustedAllowedRootRegistration};

    const PERSON: &str = "notebook-selected-person";
    const EPOCH: &str = "notebook-selected-epoch";

    struct Fixture {
        root: PathBuf,
        source: PathBuf,
        picker: DesktopFilePickerState,
        files: FileAccessScope,
        read_reference: String,
        now: u64,
    }

    impl Fixture {
        fn new() -> Self {
            let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .canonicalize()
                .expect("workspace");
            let root = workspace
                .join(".notebook-build/source-fixtures")
                .join(format!(
                    "selected-{}",
                    ipc::random_hex(12).expect("fixture id")
                ));
            fs::create_dir_all(root.join("source")).expect("fixture root");
            let source = root.join("source/original.txt");
            fs::write(&source, b"original").expect("original fixture");
            fs::write(root.join("source/sibling.txt"), b"sibling").expect("sibling fixture");
            let picker = DesktopFilePickerState::default();
            let read_reference = select(&picker, &source, SystemFilePickerMode::Files, None);
            Self {
                root,
                source,
                picker,
                files: FileAccessScope::new(PERSON.into(), None).expect("file scope"),
                read_reference,
                now: ipc::unix_time_ms().expect("clock"),
            }
        }

        fn prepare(
            &self,
            edit_intent: bool,
        ) -> (SelectedWriteReference, NotebookSourcePrepareSelectedResult) {
            let write = SelectedWriteReference::new(self.picker.registry());
            let result = prepare_selected_source(
                &write,
                &self.files,
                self.request(edit_intent),
                self.now,
                |reference| {
                    resolve_selected_source(&self.picker, PERSON, EPOCH, reference, self.now)
                },
                || Ok(()),
            )
            .expect("prepare selected source");
            (write, result)
        }

        fn request(&self, edit_intent: bool) -> NotebookSourcePrepareSelectedRequest {
            NotebookSourcePrepareSelectedRequest {
                read_reference_id: self.read_reference.clone(),
                edit_intent,
            }
        }

        fn authority(&self) -> SourceSessionAuthority {
            SourceSessionAuthority::new(
                self.files.clone(),
                "notebook-selected-workspace".into(),
                EPOCH.into(),
            )
            .expect("source authority")
        }

        fn assert_read_retained(&self) {
            self.picker
                .registry()
                .resolve(
                    &self.read_reference,
                    &self.files,
                    FileReferenceCapability::Read,
                    self.now,
                )
                .expect("picker owns the original Read reference");
        }
    }

    fn select(
        picker: &DesktopFilePickerState,
        path: &Path,
        mode: SystemFilePickerMode,
        component_scope: Option<SystemFilePickerComponentScope>,
    ) -> String {
        let component = component_scope.is_some();
        let request = CommandEnvelope::new(
            ipc::fresh_trace().expect("trace"),
            "notebook-selected-picker-command",
            crate::file_picker::SYSTEM_FILE_PICKER_REGISTER_COMMAND,
            SystemFilePickerRegisterRequest {
                component_scope,
                request: SystemFilePickerRequest {
                    request_id: "notebook-selected-picker".into(),
                    mode,
                    multiple: false,
                    recursive: false,
                    title: None,
                    filters: vec![],
                    purpose: "notebook.original_file.open".into(),
                },
                selected_paths: vec![path.to_string_lossy().into_owned()],
            },
        )
        .expect("picker command");
        let response = picker
            .handle_register(request, Some(PERSON))
            .expect("register selection");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("picker failed")
        };
        if !component {
            picker
                .bind_native_selection_epoch(&data, PERSON, EPOCH)
                .expect("bind selection epoch");
        }
        data.items[0].item_ref.clone()
    }

    struct Gate;
    impl SourceCommitGate for Gate {
        fn run(
            &mut self,
            effect: &mut dyn FnMut() -> Result<(), NotebookSourceFailure>,
        ) -> Result<(), NotebookSourceFailure> {
            effect()
        }
    }

    #[test]
    fn selected_source_private_dto_rejects_paths_and_client_write_references() {
        let value = serde_json::json!({ "read_reference_id": "file-ref-01", "edit_intent": true });
        assert!(
            serde_json::from_value::<NotebookSourcePrepareSelectedRequest>(value.clone()).is_ok()
        );
        for (key, extra) in [
            ("path", serde_json::json!("C:/not-selected.txt")),
            ("write_reference_id", serde_json::json!("file-ref-write")),
            ("person_id", serde_json::json!("another-person")),
            ("workspace_id", serde_json::json!("another-workspace")),
        ] {
            let mut request = value.clone();
            request[key] = extra;
            assert!(
                serde_json::from_value::<NotebookSourcePrepareSelectedRequest>(request).is_err()
            );
        }
        assert!(
            serde_json::from_value::<NotebookSourcePrepareSelectedRequest>(
                serde_json::json!({ "read_reference_id": "file-ref-01" }),
            )
            .is_err()
        );
    }

    #[test]
    fn selected_source_same_file_write_reuses_native_save_and_conflict_contract() {
        for external_change in [false, true] {
            let fixture = Fixture::new();
            let registry = fixture.picker.registry();
            let before = registry
                .refresh_existing(&fixture.read_reference, &fixture.files, fixture.now)
                .unwrap();
            let (write, prepared) = fixture.prepare(true);
            let write_id = prepared
                .write_reference_id
                .as_deref()
                .expect("separate Write reference");
            assert_ne!(write_id, fixture.read_reference);
            assert_eq!(prepared.display_name, "original.txt");
            assert_eq!(
                registry
                    .refresh_existing(&fixture.read_reference, &fixture.files, fixture.now,)
                    .unwrap(),
                before,
                "Read reference is not elevated or renewed"
            );
            assert_eq!(
                registry
                    .resolve(
                        &fixture.read_reference,
                        &fixture.files,
                        FileReferenceCapability::Write,
                        fixture.now,
                    )
                    .unwrap_err()
                    .kind(),
                FileErrorKind::AccessDenied
            );
            let writable = registry
                .refresh_existing(write_id, &fixture.files, fixture.now)
                .unwrap();
            assert_eq!(writable.expires_at_unix_ms, before.expires_at_unix_ms);
            assert!(
                !writable
                    .capabilities
                    .contains(&FileReferenceCapability::Create)
            );
            assert!(
                !writable
                    .capabilities
                    .contains(&FileReferenceCapability::Enumerate)
            );
            assert_eq!(
                registry
                    .resolve(
                        write_id,
                        &fixture.files,
                        FileReferenceCapability::Write,
                        fixture.now,
                    )
                    .unwrap()
                    .as_path(),
                fixture.source.canonicalize().unwrap()
            );
            let public = serde_json::to_value(&prepared).unwrap();
            assert_eq!(public.as_object().unwrap().len(), 3);
            assert!(public.get("path").is_none());
            write.transfer().unwrap();
            drop(write);

            let service = SourceSessionService::new(Arc::clone(&registry), &fixture.root)
                .expect("existing native source service");
            let authority = fixture.authority();
            let opened = service
                .open(
                    &authority,
                    &NotebookSourceOpenRequest {
                        read_reference_id: prepared.read_reference_id,
                        write_reference_id: prepared.write_reference_id,
                    },
                    fixture.now,
                )
                .expect("open prepared references");
            assert!(opened.save_supported);
            let read = service
                .read(
                    &authority,
                    &NotebookSourceReadRequest {
                        session_id: opened.session_id.clone(),
                        baseline_id: opened.baseline.version_id.clone(),
                        offset: 0,
                        max_bytes: NOTEBOOK_SOURCE_CHUNK_MAX_BYTES,
                    },
                    fixture.now,
                )
                .expect("read selected source");
            assert!(read.end_of_file);
            assert_eq!(read.bytes, b"original");
            let content = b"edited original";
            service
                .save_begin(
                    &authority,
                    &NotebookSourceSaveBeginRequest {
                        session_id: opened.session_id.clone(),
                        operation_id: "selected-save".into(),
                        expected_baseline_id: opened.baseline.version_id,
                        byte_length: content.len() as u64,
                        sha256: format!("{:x}", Sha256::digest(content)),
                    },
                    fixture.now,
                )
                .expect("begin existing bounded save");
            service
                .save_chunk(
                    &authority,
                    &NotebookSourceSaveChunkRequest {
                        session_id: opened.session_id.clone(),
                        operation_id: "selected-save".into(),
                        offset: 0,
                        bytes: content.to_vec(),
                    },
                    fixture.now,
                )
                .expect("stage existing bounded save");
            if external_change {
                fs::write(&fixture.source, b"external").unwrap();
            }
            let receipt = service
                .save_commit(
                    &authority,
                    &NotebookSourceSaveCommitRequest {
                        session_id: opened.session_id.clone(),
                        operation_id: "selected-save".into(),
                    },
                    &mut Gate,
                )
                .expect("existing native commit");
            if external_change {
                assert_eq!(receipt.state, NotebookSourceSaveState::Failed);
                assert_eq!(receipt.failure, Some(NotebookSourceFailure::SourceChanged));
                assert_eq!(fs::read(&fixture.source).unwrap(), b"external");
            } else {
                assert_eq!(receipt.state, NotebookSourceSaveState::Saved);
                assert_eq!(fs::read(&fixture.source).unwrap(), content);
            }
            assert_eq!(
                fs::read(fixture.root.join("source/sibling.txt")).unwrap(),
                b"sibling"
            );
            service
                .close(
                    &authority,
                    &NotebookSourceCloseRequest {
                        session_id: opened.session_id,
                    },
                )
                .unwrap();
        }
    }

    #[test]
    fn selected_source_no_edit_intent_or_readonly_attribute_opens_readonly() {
        for readonly in [false, true] {
            let fixture = Fixture::new();
            if readonly {
                let mut permissions = fixture.source.metadata().unwrap().permissions();
                permissions.set_readonly(true);
                fs::set_permissions(&fixture.source, permissions).unwrap();
            }
            let (write, prepared) = fixture.prepare(readonly);
            assert!(prepared.write_reference_id.is_none());
            let service =
                SourceSessionService::new(fixture.picker.registry(), &fixture.root).unwrap();
            let authority = fixture.authority();
            let opened = service
                .open(
                    &authority,
                    &NotebookSourceOpenRequest {
                        read_reference_id: prepared.read_reference_id,
                        write_reference_id: prepared.write_reference_id,
                    },
                    fixture.now,
                )
                .expect("valid read-only source");
            assert!(!opened.save_supported);
            assert_eq!(
                opened.save_unavailable_reason,
                Some(NotebookSourceFailure::PermissionDenied)
            );
            service
                .close(
                    &authority,
                    &NotebookSourceCloseRequest {
                        session_id: opened.session_id,
                    },
                )
                .unwrap();
            drop(write);
            fixture.assert_read_retained();
        }
    }

    #[test]
    fn selected_source_rejects_cross_owner_expiry_directory_and_wrong_epoch() {
        let fixture = Fixture::new();
        let registry = fixture.picker.registry();
        let expires_at = registry
            .refresh_existing(&fixture.read_reference, &fixture.files, fixture.now)
            .unwrap()
            .expires_at_unix_ms
            .unwrap();
        let another = FileAccessScope::new("another-person".into(), None).unwrap();
        for (files, epoch, now, expected) in [
            (
                &another,
                EPOCH,
                fixture.now,
                NotebookSourceFailure::PermissionDenied,
            ),
            (
                &fixture.files,
                EPOCH,
                expires_at,
                NotebookSourceFailure::ReferenceExpired,
            ),
            (
                &fixture.files,
                "another-epoch",
                fixture.now,
                NotebookSourceFailure::PermissionDenied,
            ),
        ] {
            let write = SelectedWriteReference::new(Arc::clone(&registry));
            assert_eq!(
                prepare_selected_source(
                    &write,
                    files,
                    fixture.request(true),
                    now,
                    |reference| resolve_selected_source(
                        &fixture.picker,
                        PERSON,
                        epoch,
                        reference,
                        now
                    ),
                    || Ok(()),
                )
                .unwrap_err(),
                expected
            );
            assert!(write.reference_id.lock().unwrap().is_none());
        }
        let directory = select(
            &fixture.picker,
            fixture.source.parent().unwrap(),
            SystemFilePickerMode::Directories,
            None,
        );
        let write = SelectedWriteReference::new(registry);
        assert_eq!(
            prepare_selected_source(
                &write,
                &fixture.files,
                NotebookSourcePrepareSelectedRequest {
                    read_reference_id: directory,
                    edit_intent: true
                },
                fixture.now,
                |_| panic!("directory must be refused before native resolution"),
                || Ok(()),
            )
            .unwrap_err(),
            NotebookSourceFailure::PermissionDenied
        );
        fixture.assert_read_retained();
    }

    #[test]
    fn selected_source_rejects_nonpicker_component_and_persistent_references() {
        let fixture = Fixture::new();
        let registry = fixture.picker.registry();
        let detached = registry
            .register_user_selection(
                fixture.files.clone(),
                &fixture.source,
                fixture.now,
                fixture.now + 60_000,
            )
            .unwrap();
        let component = select(
            &fixture.picker,
            &fixture.source,
            SystemFilePickerMode::Files,
            Some(SystemFilePickerComponentScope {
                component_id: "yichen.research_reader".into(),
                instance_id: "component-instance".into(),
            }),
        );
        let root = registry
            .register_root(TrustedAllowedRootRegistration {
                scope: fixture.files.clone(),
                kind: FileReferenceRootKind::Workspace,
                path: fixture.source.parent().unwrap().to_path_buf(),
                access: AllowedRootAccess::ReadOnly,
            })
            .unwrap();
        let persistent = registry
            .issue_existing(
                &root,
                Path::new("original.txt"),
                FileReferenceLifetime::Persistent,
                fixture.now,
            )
            .unwrap();
        let derived_write = registry
            .register_user_save_target(
                fixture.files.clone(),
                &fixture.source,
                fixture.now,
                fixture.now + 60_000,
            )
            .unwrap();
        for reference in [
            detached.reference_id,
            component,
            persistent.reference_id,
            derived_write.reference_id,
        ] {
            let write = SelectedWriteReference::new(Arc::clone(&registry));
            assert_eq!(
                prepare_selected_source(
                    &write,
                    &fixture.files,
                    NotebookSourcePrepareSelectedRequest {
                        read_reference_id: reference,
                        edit_intent: true
                    },
                    fixture.now,
                    |reference| resolve_selected_source(
                        &fixture.picker,
                        PERSON,
                        EPOCH,
                        reference,
                        fixture.now
                    ),
                    || Ok(()),
                )
                .unwrap_err(),
                NotebookSourceFailure::PermissionDenied
            );
            assert!(write.reference_id.lock().unwrap().is_none());
        }
        fixture.assert_read_retained();
    }

    #[test]
    fn selected_source_missing_or_changed_kind_is_not_readonly_success() {
        for directory in [false, true] {
            let fixture = Fixture::new();
            fs::remove_file(&fixture.source).unwrap();
            if directory {
                fs::create_dir(&fixture.source).unwrap();
            }
            let write = SelectedWriteReference::new(fixture.picker.registry());
            assert_eq!(
                prepare_selected_source(
                    &write,
                    &fixture.files,
                    fixture.request(true),
                    fixture.now,
                    |_| panic!("changed source must fail before native resolution"),
                    || Ok(()),
                )
                .unwrap_err(),
                NotebookSourceFailure::SourceChanged
            );
            assert!(write.reference_id.lock().unwrap().is_none());
        }
    }

    #[test]
    fn selected_source_prospective_race_revokes_only_the_new_reference() {
        let fixture = Fixture::new();
        let registry = fixture.picker.registry();
        let write = SelectedWriteReference::new(Arc::clone(&registry));
        fs::remove_file(&fixture.source).unwrap();
        assert_eq!(
            write
                .register(
                    &fixture.files,
                    &fixture.source,
                    fixture.now,
                    fixture.now + 60_000,
                )
                .unwrap_err(),
            NotebookSourceFailure::SourceChanged
        );
        let new_reference = write
            .reference_id
            .lock()
            .unwrap()
            .as_ref()
            .map(|write| write.reference_id.clone())
            .expect("new candidate tracked");
        drop(write);
        assert_eq!(
            registry
                .resolve(
                    &new_reference,
                    &fixture.files,
                    FileReferenceCapability::Create,
                    fixture.now,
                )
                .unwrap_err()
                .kind(),
            FileErrorKind::ReferenceNotFound
        );
        fs::write(&fixture.source, b"restored").unwrap();
        fixture.assert_read_retained();
    }

    #[test]
    fn selected_source_failed_scope_or_response_revokes_only_the_new_write() {
        for response_failure in [false, true] {
            let fixture = Fixture::new();
            let registry = fixture.picker.registry();
            let write = SelectedWriteReference::new(Arc::clone(&registry));
            let prepared = prepare_selected_source(
                &write,
                &fixture.files,
                fixture.request(true),
                fixture.now,
                |reference| {
                    resolve_selected_source(&fixture.picker, PERSON, EPOCH, reference, fixture.now)
                },
                || {
                    if response_failure {
                        Ok(())
                    } else {
                        Err(NotebookSourceFailure::PermissionDenied)
                    }
                },
            );
            if response_failure {
                assert!(
                    CommandResponseEnvelope::succeeded(
                        ipc::fresh_trace().unwrap(),
                        "invalid command id",
                        prepared.unwrap(),
                    )
                    .is_err()
                );
            } else {
                assert_eq!(
                    prepared.unwrap_err(),
                    NotebookSourceFailure::PermissionDenied
                );
            }
            let new_reference = write
                .reference_id
                .lock()
                .unwrap()
                .as_ref()
                .map(|write| write.reference_id.clone())
                .expect("new Write tracked");
            drop(write);
            assert_eq!(
                registry
                    .resolve(
                        &new_reference,
                        &fixture.files,
                        FileReferenceCapability::Write,
                        fixture.now,
                    )
                    .unwrap_err()
                    .kind(),
                FileErrorKind::ReferenceNotFound
            );
            fixture.assert_read_retained();
            assert_eq!(fs::read(&fixture.source).unwrap(), b"original");
        }
    }
}
