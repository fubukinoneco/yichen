use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    FileReadChunk, FileReferenceCapability, FileReferenceKind, Retryability,
    SYSTEM_FILE_PICKER_MAX_ENUMERATION_DEPTH, SystemFilePickerEnumerateRequest,
    SystemFilePickerEnumerateResult, SystemFilePickerEnumeratedItem, SystemFilePickerItem,
    SystemFilePickerItemKind, SystemFilePickerMode, SystemFilePickerReadRequest,
    SystemFilePickerRegisterRequest, SystemFilePickerReleaseRequest, SystemFilePickerReleaseResult,
    SystemFilePickerRenewRequest, SystemFilePickerRenewResult, SystemFilePickerSelection,
    SystemFilePickerSelectionStatus, SystemSaveFileCommandRequest, SystemSaveFileFailure,
    SystemSaveFileRequest, SystemSaveFileResult, SystemSaveFileStatus, TraceContext,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope, FileReferenceLifetime, FileService};
#[cfg(windows)]
use yichen_files::local_save::{
    LocalOverwriteError, LocalOverwriteGate, LocalOverwriteStep, LocalSaveOutcome, LocalSaveOwner,
    LocalSaveReadbackState, LocalSaveTarget,
};
#[cfg(all(test, windows))]
use yichen_files::local_save::save_bytes;

use crate::ipc::random_hex;

pub const SYSTEM_FILE_PICKER_REGISTER_COMMAND: &str = "system_file_picker.register";
pub const SYSTEM_FILE_PICKER_SAVE_FILE_COMMAND: &str = "system_file_picker.save_file";
pub const SYSTEM_FILE_PICKER_READ_COMMAND: &str = "system_file_picker.read";
pub const SYSTEM_FILE_PICKER_ENUMERATE_COMMAND: &str = "system_file_picker.enumerate";
pub const SYSTEM_FILE_PICKER_RELEASE_COMMAND: &str = "system_file_picker.release";
pub const SYSTEM_FILE_PICKER_RENEW_COMMAND: &str = "system_file_picker.renew";
const SELECTION_TTL_MS: u64 = 600_000;
const LONG_FORM_SELECTION_TTL_MS: u64 = 86_400_000;
const ENUMERATED_REFERENCE_TTL_MS: u64 = 86_400_000;
const RENEWED_REFERENCE_TTL_MS: u64 = 86_400_000;
const MAX_ENUMERATION_SCAN_ITEMS: usize = 20_000;
const MAX_ACTIVE_ITEMS: usize = 4_096;

#[derive(Debug, Clone)]
struct SelectedPathRecord {
    person_id: String,
    selection_id: String,
    component_id: Option<String>,
    instance_id: Option<String>,
    native_epoch: Option<String>,
    beichen_borrow_source: Option<yichen_files::exact_local_read::ExactLocalFileRead>,
    expires_at_unix_ms: u64,
}

#[derive(Default)]
pub struct DesktopFilePickerState {
    items: Mutex<HashMap<String, SelectedPathRecord>>,
    files: Arc<ControlledFileRegistry>,
    #[cfg(windows)]
    save_dialog_open: std::sync::atomic::AtomicBool,
}

#[cfg(windows)]
pub(crate) struct NativeSaveDialogPermit<'a>(&'a std::sync::atomic::AtomicBool);

#[cfg(windows)]
impl Drop for NativeSaveDialogPermit<'_> {
    fn drop(&mut self) { self.0.store(false, std::sync::atomic::Ordering::Release); }
}

impl DesktopFilePickerState {
    #[cfg(windows)]
    pub(crate) fn begin_native_save_dialog(&self) -> Result<NativeSaveDialogPermit<'_>, &'static str> {
        use std::sync::atomic::Ordering;
        self.save_dialog_open.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "file_picker.dialog_unavailable")?;
        Ok(NativeSaveDialogPermit(&self.save_dialog_open))
    }

    pub fn registry(&self) -> Arc<ControlledFileRegistry> {
        Arc::clone(&self.files)
    }

    pub(crate) fn bind_native_selection_epoch(
        &self,
        selection: &SystemFilePickerSelection,
        person_id: &str,
        epoch: &str,
    ) -> Result<(), &'static str> {
        if selection.status != SystemFilePickerSelectionStatus::Selected { return Ok(()); }
        let selection_id = selection.selection_id.as_deref().ok_or("file_picker.selection_invalid")?;
        let now = current_time_ms()?;
        let mut items = self.items.lock().map_err(|_| "file_picker.state_unavailable")?;
        for item in &selection.items {
            let record = items.get(&item.item_ref).ok_or("file_picker.reference_scope_mismatch")?;
            if record.person_id != person_id || record.selection_id != selection_id
                || record.component_id.is_some() || record.instance_id.is_some()
                || record.expires_at_unix_ms <= now
                || record.native_epoch.as_deref().is_some_and(|existing| existing != epoch)
            { return Err("file_picker.reference_scope_mismatch"); }
        }
        for item in &selection.items {
            items.get_mut(&item.item_ref).expect("checked same locked records").native_epoch = Some(epoch.into());
        }
        Ok(())
    }

    /// Paths stay inside the trusted native caller. The file domain must still
    /// strict-open the selected entity; this registry lookup is not a file cap.
    pub(crate) fn resolve_native_transfer_selection(
        &self,
        person_id: &str,
        epoch: &str,
        item_ref: &str,
        kind: FileReferenceKind,
        now: u64,
    ) -> Result<PathBuf, &'static str> {
        let record = self.items.lock().map_err(|_| "file_picker.state_unavailable")?
            .get(item_ref).cloned().ok_or("file_picker.reference_scope_mismatch")?;
        if record.person_id != person_id || record.component_id.is_some() || record.instance_id.is_some()
            || record.native_epoch.as_deref() != Some(epoch) || record.expires_at_unix_ms <= now
        { return Err("file_picker.reference_scope_mismatch"); }
        let scope = FileAccessScope::new(person_id.to_owned(), None).map_err(|_| "file_picker.scope_invalid")?;
        let resolved = self.files.resolve(item_ref, &scope, FileReferenceCapability::Read, now)
            .map_err(|_| "file_picker.read_unavailable")?;
        if resolved.kind() != kind { return Err("file_picker.selection_invalid"); }
        Ok(resolved.as_path().to_path_buf())
    }

    pub(crate) fn resolve_beichen_borrow_source(
        &self, person_id: &str, epoch: &str, item_ref: &str, now: u64,
    ) -> Result<Option<yichen_files::exact_local_read::ExactLocalFileRead>, &'static str> {
        self.resolve_native_transfer_selection(person_id, epoch, item_ref, FileReferenceKind::File, now)?;
        let items = self.items.lock().map_err(|_| "file_picker.state_unavailable")?;
        let item = items.get(item_ref).filter(|item| item.person_id == person_id
            && item.native_epoch.as_deref() == Some(epoch) && item.expires_at_unix_ms > now)
            .ok_or("file_picker.reference_scope_mismatch")?;
        Ok(item.beichen_borrow_source.clone())
    }

    /// Tracks the private Notebook bridge's separate Write reference under the
    /// same selection, so the existing picker release/renew operations own it.
    pub(crate) fn bind_derived_native_write_reference(
        &self,
        read_ref: &str,
        write_ref: &str,
        person_id: &str,
        epoch: &str,
        now: u64,
    ) -> Result<(), &'static str> {
        if read_ref == write_ref {
            return Err("file_picker.reference_binding_invalid");
        }
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        let read = self.files.refresh_existing(read_ref, &scope, now)
            .map_err(|_| "file_picker.reference_invalid")?;
        let write = self.files.refresh_existing(write_ref, &scope, now)
            .map_err(|_| "file_picker.reference_invalid")?;
        let read_expiry = read.expires_at_unix_ms.ok_or("file_picker.reference_binding_invalid")?;
        let write_expiry = write.expires_at_unix_ms.ok_or("file_picker.reference_binding_invalid")?;
        if read.kind != FileReferenceKind::File
            || read.root_kind != yichen_contracts::FileReferenceRootKind::UserSelection
            || read.capabilities != [FileReferenceCapability::Read]
            || write.kind != FileReferenceKind::File
            || write.root_kind != yichen_contracts::FileReferenceRootKind::UserSelection
            || !write.capabilities.contains(&FileReferenceCapability::Write)
            || write.capabilities.contains(&FileReferenceCapability::Create)
            || write.capabilities.contains(&FileReferenceCapability::Enumerate)
            || write_expiry > read_expiry
        {
            return Err("file_picker.reference_binding_invalid");
        }
        let mut items = self.items.lock().map_err(|_| "file_picker.state_unavailable")?;
        let original = items.get(read_ref).cloned().ok_or("file_picker.reference_scope_mismatch")?;
        if original.person_id != person_id
            || original.component_id.is_some()
            || original.instance_id.is_some()
            || original.native_epoch.as_deref() != Some(epoch)
            || original.expires_at_unix_ms <= now
            || read_expiry > original.expires_at_unix_ms
        {
            return Err("file_picker.reference_scope_mismatch");
        }
        if items.contains_key(write_ref) {
            return Err("file_picker.reference_binding_invalid");
        }
        if items.len() >= MAX_ACTIVE_ITEMS {
            return Err("file_picker.capacity_reached");
        }
        items.insert(write_ref.to_owned(), SelectedPathRecord {
            expires_at_unix_ms: write_expiry,
            beichen_borrow_source: None,
            ..original
        });
        Ok(())
    }

    pub(crate) fn release_bound_native_reference(
        &self,
        item_ref: &str,
        person_id: &str,
        epoch: &str,
    ) -> Result<bool, &'static str> {
        let mut items = self.items.lock().map_err(|_| "file_picker.state_unavailable")?;
        let Some(record) = items.get(item_ref) else { return Ok(false) };
        if record.person_id != person_id
            || record.component_id.is_some()
            || record.instance_id.is_some()
            || record.native_epoch.as_deref() != Some(epoch)
        {
            return Err("file_picker.reference_scope_mismatch");
        }
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        self.files.revoke_references(&[item_ref.to_owned()], &scope)
            .map_err(|_| "file_picker.release_failed")?;
        items.remove(item_ref);
        Ok(true)
    }

    pub fn handle_register(
        &self,
        request: CommandEnvelope<SystemFilePickerRegisterRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<SystemFilePickerSelection>, &'static str> {
        let trace = validate_request(&request)?;
        let command_id = request.command_id;
        let Some(person_id) = person_id else {
            return failed_response(
                trace,
                command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.request_invalid")?;
        let now = current_time_ms()?;
        match self.register_at(&request.payload, person_id, now) {
            Ok(selection) => CommandResponseEnvelope::succeeded(trace, command_id, selection)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(code) => failed_response(
                trace,
                command_id,
                code,
                ErrorCategory::Validation,
                Retryability::Manual,
            ),
        }
    }

    #[cfg(any(test, not(windows)))]
    pub fn handle_save_file<F>(
        &self,
        request: CommandEnvelope<SystemSaveFileCommandRequest>,
        person_id: Option<&str>,
        select_target: F,
    ) -> Result<CommandResponseEnvelope<SystemSaveFileResult>, &'static str>
    where
        F: FnOnce(&SystemSaveFileRequest) -> Result<Option<PathBuf>, SystemSaveFileFailure>,
    {
        self.save_file_operation(request, person_id, |payload, _| match select_target(payload) {
            Ok(Some(target)) => save_file_to_target(payload, &target),
            Ok(None) => Ok(cancelled_save_result()),
            Err(failure) => Ok(failed_save_result(failure)),
        })
    }

    #[cfg(windows)]
    pub(crate) fn handle_native_save_file(
        &self,
        request: CommandEnvelope<SystemSaveFileCommandRequest>,
        window: &tauri::Window,
        mut authority: Option<NativeLocalSaveAuthority<'_>>,
        select_target: impl FnOnce(&SystemSaveFileRequest) -> Result<Option<PathBuf>, SystemSaveFileFailure>,
    ) -> Result<CommandResponseEnvelope<SystemSaveFileResult>, &'static str> {
        let scope = authority.as_ref().map(|value| value.scope);
        let person = scope.map(|value| value.native.owner_person_id.as_str());
        self.save_file_operation(request, person, |payload, command_id| {
            let authority = authority.as_mut().ok_or("identity.authentication_required")?;
            authority.check()?;
            let dialog_permit = self.begin_native_save_dialog()?;
            let target = match select_target(payload) {
                Ok(Some(path)) => LocalSaveTarget::from_native_dialog(path, &payload.format),
                Ok(None) => return Ok(cancelled_save_result()),
                Err(failure) => Err(failure),
            };
            let target = match target {
                Ok(target) => target,
                Err(failure) => return Ok(failed_save_result(failure)),
            };
            let Some(selection) = NativeLocalSaveSelection::confirm(target, window, authority)? else {
                return Ok(cancelled_save_result());
            };
            drop(dialog_permit);
            selection.save_bytes(&payload.bytes, &authority.component_operation_key(command_id), authority)
        })
    }

    fn save_file_operation(
        &self,
        request: CommandEnvelope<SystemSaveFileCommandRequest>,
        person_id: Option<&str>,
        operation: impl FnOnce(&SystemSaveFileRequest, &str) -> Result<SystemSaveFileResult, &'static str>,
    ) -> Result<CommandResponseEnvelope<SystemSaveFileResult>, &'static str> {
        let trace = validate_save_request(&request)?;
        let command_id = request.command_id;
        let Some(_person_id) = person_id else {
            return failed_response(
                trace,
                command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.save_file_request_invalid")?;

        let result = operation(&request.payload.file, &command_id)?;
        result
            .validate()
            .map_err(|_| "file_picker.save_file_result_invalid")?;
        CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_read(
        &self,
        request: CommandEnvelope<SystemFilePickerReadRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<FileReadChunk>, &'static str> {
        let trace = validate_named_request(&request, SYSTEM_FILE_PICKER_READ_COMMAND)?;
        let command_id = request.command_id;
        let Some(person_id) = person_id else {
            return failed_response(
                trace,
                command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.read_request_invalid")?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        if !self.reference_owner_matches(
            &request.payload.read.reference_id,
            person_id,
            request.payload.component_scope.as_ref(),
        )? {
            return Err("file_picker.reference_scope_mismatch");
        }
        let chunk = FileService::new(&self.files)
            .read(&request.payload.read, &scope, current_time_ms()?)
            .map_err(|_| "file_picker.read_unavailable")?;
        CommandResponseEnvelope::succeeded(trace, command_id, chunk)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_enumerate(
        &self,
        request: CommandEnvelope<SystemFilePickerEnumerateRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<SystemFilePickerEnumerateResult>, &'static str> {
        let trace = validate_named_request(&request, SYSTEM_FILE_PICKER_ENUMERATE_COMMAND)?;
        let command_id = request.command_id;
        let Some(person_id) = person_id else {
            return failed_response(
                trace,
                command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.enumerate_request_invalid")?;
        let now = current_time_ms()?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        if !self.reference_owner_matches(
            &request.payload.directory_ref,
            person_id,
            request.payload.component_scope.as_ref(),
        )? {
            return Err("file_picker.reference_scope_mismatch");
        }
        let resolved = self
            .files
            .resolve(
                &request.payload.directory_ref,
                &scope,
                FileReferenceCapability::Enumerate,
                now,
            )
            .map_err(|_| "file_picker.directory_reference_invalid")?;
        if resolved.kind() != FileReferenceKind::Directory {
            return Err("file_picker.directory_reference_invalid");
        }
        let (entries, scan_truncated) = enumerate_directory_entries(
            resolved.as_path(),
            request.payload.recursive,
            &request.payload.extensions,
        )?;
        let requested_limit = usize::from(request.payload.max_items);
        let truncated = scan_truncated || entries.len() > requested_limit;
        let expires_at_unix_ms = now
            .checked_add(ENUMERATED_REFERENCE_TTL_MS)
            .ok_or("file_picker.time_invalid")?;
        let chosen = entries
            .into_iter()
            .take(requested_limit)
            .collect::<Vec<_>>();
        let mut active_items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        active_items.retain(|_, record| record.expires_at_unix_ms > now);
        if active_items.len().saturating_add(chosen.len()) > MAX_ACTIVE_ITEMS {
            return Err("file_picker.capacity_reached");
        }
        let mut issued_refs = Vec::with_capacity(chosen.len());
        let mut result_items = Vec::with_capacity(chosen.len());
        for entry in chosen {
            let reference = match self.files.issue_readonly_descendant(
                &request.payload.directory_ref,
                &scope,
                &entry.relative_path,
                FileReferenceLifetime::Session { expires_at_unix_ms },
                now,
            ) {
                Ok(reference) => reference,
                Err(_) => {
                    let _ = self.files.revoke_references(&issued_refs, &scope);
                    return Err("file_picker.directory_entry_invalid");
                }
            };
            issued_refs.push(reference.reference_id.clone());
            result_items.push(SystemFilePickerEnumeratedItem {
                item_ref: reference.reference_id,
                display_name: reference.display_name,
                kind: SystemFilePickerItemKind::File,
                relative_display_path: entry.relative_display_path,
                size_bytes: entry.size_bytes,
            });
        }
        let result = SystemFilePickerEnumerateResult {
            directory_ref: request.payload.directory_ref,
            items: result_items,
            truncated,
        };
        if result.validate().is_err() {
            let _ = self.files.revoke_references(&issued_refs, &scope);
            return Err("file_picker.enumerate_result_invalid");
        }
        let enumeration_id = format!("enumeration-{}", random_hex(16)?);
        for item_ref in &issued_refs {
            active_items.insert(
                item_ref.clone(),
                SelectedPathRecord {
                    person_id: person_id.to_owned(),
                    selection_id: enumeration_id.clone(),
                    component_id: request
                        .payload
                        .component_scope
                        .as_ref()
                        .map(|scope| scope.component_id.clone()),
                    instance_id: request
                        .payload
                        .component_scope
                        .as_ref()
                        .map(|scope| scope.instance_id.clone()),
                    native_epoch: None,
                    beichen_borrow_source: None,
                    expires_at_unix_ms,
                },
            );
        }
        drop(active_items);
        CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn mapping_is_valid(
        &self,
        person_id: &str,
        selection: &SystemFilePickerSelection,
        component_scope: Option<&yichen_contracts::SystemFilePickerComponentScope>,
        now_unix_ms: u64,
    ) -> Result<bool, &'static str> {
        let items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        let Some(selection_id) = selection.selection_id.as_deref() else {
            return Ok(false);
        };
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        Ok(selection.items.iter().all(|item| {
            items.get(&item.item_ref).is_some_and(|record| {
                record.person_id == person_id
                    && record.selection_id == selection_id
                    && owner_matches(record, component_scope)
                    && record.expires_at_unix_ms > now_unix_ms
                    && self
                        .files
                        .resolve(
                            &item.item_ref,
                            &scope,
                            FileReferenceCapability::Read,
                            now_unix_ms,
                        )
                        .is_ok()
            })
        }))
    }

    pub fn handle_release(
        &self,
        request: CommandEnvelope<SystemFilePickerReleaseRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<SystemFilePickerReleaseResult>, &'static str> {
        let trace = validate_named_request(&request, SYSTEM_FILE_PICKER_RELEASE_COMMAND)?;
        let command_id = request.command_id;
        let person_id = person_id.ok_or("identity.authentication_required")?;
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.release_request_invalid")?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        let releasable = {
            let items = self
                .items
                .lock()
                .map_err(|_| "file_picker.state_unavailable")?;
            let mut releasable = Vec::with_capacity(request.payload.item_refs.len());
            for item_ref in &request.payload.item_refs {
                match items.get(item_ref) {
                    Some(record)
                        if record.person_id == person_id
                            && owner_matches(record, request.payload.component_scope.as_ref()) =>
                    {
                        releasable.push(item_ref.clone());
                    }
                    Some(_) => return Err("file_picker.reference_scope_mismatch"),
                    None => {}
                }
            }
            releasable
        };
        let released = if releasable.is_empty() {
            Vec::new()
        } else {
            self.files
                .revoke_references(&releasable, &scope)
                .map_err(|_| "file_picker.release_failed")?
        };
        if !released.is_empty() {
            let mut items = self
                .items
                .lock()
                .map_err(|_| "file_picker.state_unavailable")?;
            for item_ref in &released {
                items.remove(item_ref);
            }
        }
        let result = SystemFilePickerReleaseResult {
            released_item_refs: released,
        };
        result
            .validate()
            .map_err(|_| "file_picker.release_result_invalid")?;
        CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_renew(
        &self,
        request: CommandEnvelope<SystemFilePickerRenewRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<SystemFilePickerRenewResult>, &'static str> {
        let trace = validate_named_request(&request, SYSTEM_FILE_PICKER_RENEW_COMMAND)?;
        let command_id = request.command_id;
        let person_id = person_id.ok_or("identity.authentication_required")?;
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.renew_request_invalid")?;
        let now = current_time_ms()?;
        let expires_at_unix_ms = now
            .checked_add(RENEWED_REFERENCE_TTL_MS)
            .ok_or("file_picker.time_invalid")?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        {
            let items = self
                .items
                .lock()
                .map_err(|_| "file_picker.state_unavailable")?;
            for item_ref in &request.payload.item_refs {
                let record = items.get(item_ref).ok_or("file_picker.reference_invalid")?;
                if record.person_id != person_id
                    || !owner_matches(record, request.payload.component_scope.as_ref())
                    || record.expires_at_unix_ms <= now
                {
                    return Err("file_picker.reference_scope_mismatch");
                }
            }
        }
        let renewed = self
            .files
            .renew_references(&request.payload.item_refs, &scope, now, expires_at_unix_ms)
            .map_err(|_| "file_picker.renew_failed")?;
        {
            let mut items = self
                .items
                .lock()
                .map_err(|_| "file_picker.state_unavailable")?;
            for item_ref in &renewed {
                items
                    .get_mut(item_ref)
                    .expect("validated picker reference")
                    .expires_at_unix_ms = expires_at_unix_ms;
            }
        }
        let result = SystemFilePickerRenewResult {
            renewed_item_refs: renewed,
            expires_at_unix_ms,
        };
        result
            .validate()
            .map_err(|_| "file_picker.renew_result_invalid")?;
        CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn component_owns_reference(
        &self,
        item_ref: &str,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        now_unix_ms: u64,
    ) -> Result<bool, &'static str> {
        let items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        Ok(items.get(item_ref).is_some_and(|record| {
            record.person_id == person_id
                && record.component_id.as_deref() == Some(component_id)
                && record.instance_id.as_deref() == Some(instance_id)
                && record.expires_at_unix_ms > now_unix_ms
        }))
    }

    /// Associates a reference issued by a trusted backend workflow with the
    /// component instance that will consume it. Resource-manager launches do
    /// not pass through the interactive picker, but component reads must still
    /// use the same owner gate as picker-created references.
    pub(crate) fn bind_existing_component_reference(
        &self,
        item_ref: &str,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
        expires_at_unix_ms: u64,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        if item_ref.is_empty()
            || component_id.is_empty()
            || component_id.len() > 128
            || instance_id.is_empty()
            || instance_id.len() > 128
            || expires_at_unix_ms <= now_unix_ms
        {
            return Err("file_picker.reference_binding_invalid");
        }
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        let resolved = self
            .files
            .resolve(item_ref, &scope, FileReferenceCapability::Read, now_unix_ms)
            .map_err(|_| "file_picker.reference_invalid")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("file_picker.reference_invalid");
        }

        let mut items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        items.retain(|_, record| record.expires_at_unix_ms > now_unix_ms);
        if let Some(existing) = items.get(item_ref) {
            if existing.person_id != person_id
                || existing.component_id.as_deref() != Some(component_id)
                || existing.instance_id.as_deref() != Some(instance_id)
            {
                return Err("file_picker.reference_scope_mismatch");
            }
        } else if items.len() >= MAX_ACTIVE_ITEMS {
            return Err("file_picker.capacity_reached");
        }
        items.insert(
            item_ref.to_owned(),
            SelectedPathRecord {
                person_id: person_id.to_owned(),
                selection_id: format!("trusted-component-{}", random_hex(16)?),
                component_id: Some(component_id.to_owned()),
                instance_id: Some(instance_id.to_owned()),
                native_epoch: None,
                beichen_borrow_source: None,
                expires_at_unix_ms,
            },
        );
        Ok(())
    }

    pub(crate) fn release_bound_component_reference(
        &self,
        item_ref: &str,
        person_id: &str,
        component_id: &str,
        instance_id: &str,
    ) -> Result<bool, &'static str> {
        let mut items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        let Some(record) = items.get(item_ref) else {
            return Ok(false);
        };
        if record.person_id != person_id
            || record.component_id.as_deref() != Some(component_id)
            || record.instance_id.as_deref() != Some(instance_id)
        {
            return Err("file_picker.reference_scope_mismatch");
        }
        items.remove(item_ref);
        drop(items);
        let _ = self.files.revoke_reference(item_ref);
        Ok(true)
    }

    fn reference_owner_matches(
        &self,
        item_ref: &str,
        person_id: &str,
        component_scope: Option<&yichen_contracts::SystemFilePickerComponentScope>,
    ) -> Result<bool, &'static str> {
        let items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        Ok(items.get(item_ref).is_some_and(|record| {
            record.person_id == person_id && owner_matches(record, component_scope)
        }))
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        let mut items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        items.clear();
        drop(items);
        self.files
            .clear()
            .map_err(|_| "file_picker.state_unavailable")?;
        Ok(())
    }

    fn register_at(
        &self,
        request: &SystemFilePickerRegisterRequest,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<SystemFilePickerSelection, &'static str> {
        request
            .validate()
            .map_err(|_| "file_picker.request_invalid")?;
        let expires_at_unix_ms = now_unix_ms
            .checked_add(selection_ttl_ms(&request.request.purpose))
            .ok_or("file_picker.time_invalid")?;
        let selection_id = format!("selection-{}", random_hex(16)?);
        let mut canonical_paths = Vec::with_capacity(request.selected_paths.len());
        let mut unique_paths = HashSet::new();
        for selected_path in &request.selected_paths {
            let path = PathBuf::from(selected_path);
            if !path.is_absolute() {
                return Err("file_picker.selection_invalid");
            }
            let canonical = path
                .canonicalize()
                .map_err(|_| "file_picker.selection_invalid")?;
            if !unique_paths.insert(canonical.clone()) {
                return Err("file_picker.selection_invalid");
            }
            let metadata = canonical
                .metadata()
                .map_err(|_| "file_picker.selection_invalid")?;
            let kind = if metadata.is_file() {
                SystemFilePickerItemKind::File
            } else if metadata.is_dir() {
                SystemFilePickerItemKind::Directory
            } else {
                return Err("file_picker.selection_invalid");
            };
            if !mode_accepts(request.request.mode, kind)
                || !filter_accepts(&canonical, request, kind)
            {
                return Err("file_picker.selection_invalid");
            }
            let size_bytes = (kind == SystemFilePickerItemKind::File).then_some(metadata.len());
            let beichen_borrow_source = if request.component_scope.is_none()
                && request.request.purpose == "ai.conversation_attachment"
                && size_bytes.is_some_and(|size| size > yichen_transfer::LOCAL_CONVERSATION_COPY_LIMIT_BYTES)
            {
                let proof = yichen_files::exact_local_read::ExactLocalFileRead::capture_selected(&path)
                    .map_err(|_| "file_picker.selection_invalid")?;
                if Some(proof.length()) != size_bytes { return Err("file_picker.selection_invalid"); }
                Some(proof)
            } else { None };
            canonical_paths.push((canonical, kind, size_bytes, beichen_borrow_source));
        }

        let mut items = self
            .items
            .lock()
            .map_err(|_| "file_picker.state_unavailable")?;
        items.retain(|_, record| record.expires_at_unix_ms > now_unix_ms);
        self.files
            .purge_expired(now_unix_ms)
            .map_err(|_| "file_picker.state_unavailable")?;
        if items.len().saturating_add(canonical_paths.len()) > MAX_ACTIVE_ITEMS {
            return Err("file_picker.capacity_reached");
        }
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "file_picker.scope_invalid")?;
        let paths = canonical_paths
            .iter()
            .map(|(path, _, _, _)| path.clone())
            .collect::<Vec<_>>();
        let references = self
            .files
            .register_user_selections(scope, &paths, now_unix_ms, expires_at_unix_ms)
            .map_err(|_| "file_picker.selection_invalid")?;
        let public_items = references
            .into_iter()
            .zip(canonical_paths.iter())
            .map(|(reference, (_, _, size_bytes, beichen_borrow_source))| {
                items.insert(
                    reference.reference_id.clone(),
                    SelectedPathRecord {
                        person_id: person_id.to_owned(),
                        selection_id: selection_id.clone(),
                        component_id: request
                            .component_scope
                            .as_ref()
                            .map(|scope| scope.component_id.clone()),
                        instance_id: request
                            .component_scope
                            .as_ref()
                            .map(|scope| scope.instance_id.clone()),
                        native_epoch: None,
                        beichen_borrow_source: beichen_borrow_source.clone(),
                        expires_at_unix_ms,
                    },
                );
                SystemFilePickerItem {
                    item_ref: reference.reference_id,
                    display_name: reference.display_name,
                    kind: match reference.kind {
                        FileReferenceKind::File => SystemFilePickerItemKind::File,
                        FileReferenceKind::Directory => SystemFilePickerItemKind::Directory,
                    },
                    size_bytes: *size_bytes,
                }
            })
            .collect::<Vec<_>>();
        drop(items);
        let selection = SystemFilePickerSelection {
            request_id: request.request.request_id.clone(),
            status: SystemFilePickerSelectionStatus::Selected,
            selection_id: Some(selection_id),
            items: public_items,
            expires_at_unix_ms: Some(expires_at_unix_ms),
        };
        if selection.validate().is_err()
            || !self.mapping_is_valid(
                person_id,
                &selection,
                request.component_scope.as_ref(),
                now_unix_ms,
            )?
        {
            let scope = FileAccessScope::new(person_id.to_owned(), None)
                .map_err(|_| "file_picker.scope_invalid")?;
            let item_refs = selection
                .items
                .iter()
                .map(|item| item.item_ref.clone())
                .collect::<Vec<_>>();
            let _ = self.files.revoke_references(&item_refs, &scope);
            let mut items = self
                .items
                .lock()
                .map_err(|_| "file_picker.state_unavailable")?;
            for item_ref in item_refs {
                items.remove(&item_ref);
            }
            return Err("file_picker.selection_invalid");
        }
        Ok(selection)
    }
}

fn owner_matches(
    record: &SelectedPathRecord,
    component_scope: Option<&yichen_contracts::SystemFilePickerComponentScope>,
) -> bool {
    match component_scope {
        Some(scope) => {
            record.component_id.as_deref() == Some(scope.component_id.as_str())
                && record.instance_id.as_deref() == Some(scope.instance_id.as_str())
        }
        None => record.component_id.is_none() && record.instance_id.is_none(),
    }
}

fn selection_ttl_ms(purpose: &str) -> u64 {
    if purpose.starts_with("yichen.reader.") || purpose == "notebook.original_file.open" {
        LONG_FORM_SELECTION_TTL_MS
    } else {
        SELECTION_TTL_MS
    }
}

struct EnumeratedDirectoryEntry {
    relative_path: PathBuf,
    relative_display_path: String,
    size_bytes: u64,
}

fn enumerate_directory_entries(
    root: &Path,
    recursive: bool,
    extensions: &[String],
) -> Result<(Vec<EnumeratedDirectoryEntry>, bool), &'static str> {
    enumerate_directory_entries_with_limit(root, recursive, extensions, MAX_ENUMERATION_SCAN_ITEMS)
}

fn enumerate_directory_entries_with_limit(
    root: &Path,
    recursive: bool,
    extensions: &[String],
    scan_limit: usize,
) -> Result<(Vec<EnumeratedDirectoryEntry>, bool), &'static str> {
    if scan_limit == 0 {
        return Err("file_picker.directory_scan_limit_invalid");
    }
    let canonical_root = root
        .canonicalize()
        .map_err(|_| "file_picker.directory_reference_invalid")?;
    let mut pending = vec![(canonical_root.clone(), 0_u8)];
    let mut files = Vec::new();
    let mut scanned = 0_usize;
    let mut truncated = false;
    while let Some((directory, depth)) = pending.pop() {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&directory).map_err(|_| "file_picker.directory_read_failed")? {
            if scanned >= scan_limit {
                truncated = true;
                break;
            }
            scanned = scanned.saturating_add(1);
            entries.push(entry.map_err(|_| "file_picker.directory_read_failed")?);
        }
        entries.sort_by_key(|entry| entry.file_name().to_string_lossy().to_lowercase());
        for entry in entries {
            let metadata = entry
                .metadata()
                .map_err(|_| "file_picker.directory_entry_invalid")?;
            if entry
                .file_type()
                .map_err(|_| "file_picker.directory_entry_invalid")?
                .is_symlink()
                || metadata_is_reparse_point(&metadata)
            {
                continue;
            }
            let path = entry.path();
            if metadata.is_dir() {
                if recursive && depth < SYSTEM_FILE_PICKER_MAX_ENUMERATION_DEPTH {
                    let canonical = path
                        .canonicalize()
                        .map_err(|_| "file_picker.directory_entry_invalid")?;
                    if canonical.starts_with(&canonical_root) {
                        pending.push((canonical, depth + 1));
                    }
                } else if recursive {
                    truncated = true;
                }
                continue;
            }
            if !metadata.is_file() || !extension_allowed(&path, extensions) {
                continue;
            }
            let canonical = path
                .canonicalize()
                .map_err(|_| "file_picker.directory_entry_invalid")?;
            if !canonical.starts_with(&canonical_root) {
                return Err("file_picker.directory_entry_invalid");
            }
            let relative_path = canonical
                .strip_prefix(&canonical_root)
                .map_err(|_| "file_picker.directory_entry_invalid")?
                .to_path_buf();
            let relative_display_path = relative_display_path(&relative_path)?;
            files.push(EnumeratedDirectoryEntry {
                relative_path,
                relative_display_path,
                size_bytes: metadata.len(),
            });
        }
        if truncated {
            break;
        }
    }
    files.sort_by(|left, right| {
        left.relative_display_path
            .to_lowercase()
            .cmp(&right.relative_display_path.to_lowercase())
    });
    Ok((files, truncated))
}

fn extension_allowed(path: &Path, extensions: &[String]) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| extensions.binary_search(&extension).is_ok())
}

fn relative_display_path(path: &Path) -> Result<String, &'static str> {
    let mut parts = Vec::new();
    for component in path.components() {
        let std::path::Component::Normal(value) = component else {
            return Err("file_picker.directory_entry_invalid");
        };
        let value = value
            .to_str()
            .ok_or("file_picker.directory_entry_invalid")?;
        if value.is_empty() || value == "." || value == ".." || value.contains(['/', '\\', '\0']) {
            return Err("file_picker.directory_entry_invalid");
        }
        parts.push(value.to_owned());
    }
    if parts.is_empty() {
        return Err("file_picker.directory_entry_invalid");
    }
    let display = parts.join("/");
    if display.len() > 1_024 {
        return Err("file_picker.directory_entry_invalid");
    }
    Ok(display)
}

#[cfg(windows)]
fn metadata_is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn metadata_is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

pub(crate) fn suggested_save_name(request: &SystemSaveFileRequest) -> String {
    if request.suggested_name.rsplit_once('.').is_some() {
        request.suggested_name.clone()
    } else {
        format!("{}.{}", request.suggested_name, request.format)
    }
}

#[cfg(windows)]
pub(crate) struct NativeLocalSaveAuthority<'a> {
    identity: &'a crate::auth::DesktopIdentityState,
    scope: &'a crate::auth::AuthenticatedInterconnectScope,
    caller: NativeLocalSaveCaller<'a>,
    component_commit: Option<std::sync::RwLockReadGuard<'a, ()>>,
}

#[cfg(windows)]
enum NativeLocalSaveCaller<'a> {
    Personal,
    Component(&'a crate::component_host::DesktopComponentState, &'a yichen_contracts::SystemFilePickerComponentScope),
    Beichen(&'a crate::beichen::DesktopBeichenState),
}

#[cfg(windows)]
impl<'a> NativeLocalSaveAuthority<'a> {
    pub(crate) fn personal(
        identity: &'a crate::auth::DesktopIdentityState,
        scope: &'a crate::auth::AuthenticatedInterconnectScope,
    ) -> Self { Self { identity, scope, caller: NativeLocalSaveCaller::Personal, component_commit: None } }

    pub(crate) fn component(
        identity: &'a crate::auth::DesktopIdentityState,
        scope: &'a crate::auth::AuthenticatedInterconnectScope,
        components: &'a crate::component_host::DesktopComponentState,
        component: &'a yichen_contracts::SystemFilePickerComponentScope,
    ) -> Self {
        Self { identity, scope, caller: NativeLocalSaveCaller::Component(components, component), component_commit: None }
    }

    pub(crate) fn beichen(
        identity: &'a crate::auth::DesktopIdentityState,
        scope: &'a crate::auth::AuthenticatedInterconnectScope,
        beichen: &'a crate::beichen::DesktopBeichenState,
    ) -> Self { Self { identity, scope, caller: NativeLocalSaveCaller::Beichen(beichen), component_commit: None } }

    fn admits<T>(&self, operation: impl FnOnce() -> T) -> Result<T, &'static str> {
        let person = &self.scope.native.owner_person_id;
        let commit = || {
            let _identity = self.identity.enter_interconnect_commit(self.scope)?;
            Ok(operation())
        };
        if self.component_commit.is_some() {
            return commit();
        }
        match &self.caller {
            NativeLocalSaveCaller::Personal => commit(),
            NativeLocalSaveCaller::Component(host, component) => host.try_with_authorized_standard_tool_scope(
                &component.component_id, &component.instance_id, person,
                "yichen.system_file_picker", &["file_picker.save_destination"], commit,
            ),
            NativeLocalSaveCaller::Beichen(beichen) => {
                let _profile = beichen.try_local_save_profile_read(person)?;
                commit()
            }
        }
    }

    pub(crate) fn check(&self) -> Result<(), &'static str> { self.admits(|| ()) }

    fn component_operation_key(&self, command_id: &str) -> String {
        let NativeLocalSaveCaller::Component(_, component) = &self.caller else {
            return format!("desktop-picker/{command_id}");
        };
        format!("desktop-component/{}:{}/{}:{}/{command_id}",
            component.component_id.len(), component.component_id,
            component.instance_id.len(), component.instance_id)
    }
}

#[cfg(windows)]
impl<'a> LocalOverwriteGate for NativeLocalSaveAuthority<'a> {
    fn begin_target_commit(&mut self) -> Result<(), LocalOverwriteError> {
        let NativeLocalSaveCaller::Component(host, component) = &self.caller else { return Ok(()); };
        drop(self.identity.enter_interconnect_commit(self.scope).map_err(|_| LocalOverwriteError::AccessDenied)?);
        let host: &'a crate::component_host::DesktopComponentState = *host;
        // Fresh durable source admission before the target is held. Only the
        // checked in-process instance scope and native identity fence survive
        // into the file transaction; no durable store call runs while locked.
        let guard = host.try_hold_standard_tool_scope(
            &component.component_id, &component.instance_id, &self.scope.native.owner_person_id,
            "yichen.system_file_picker", &["file_picker.save_destination"],
        ).map_err(|_| LocalOverwriteError::AccessDenied)?;
        self.component_commit = Some(guard);
        Ok(())
    }

    fn end_target_commit(&mut self) { self.component_commit = None; }

    fn run(
        &mut self,
        _: Option<LocalOverwriteStep>,
        effect: &mut dyn FnMut() -> Result<(), LocalOverwriteError>,
    ) -> Result<(), LocalOverwriteError> {
        self.admits(effect).map_err(|_| LocalOverwriteError::AccessDenied)?
    }
}

#[cfg(windows)]
pub(crate) struct NativeLocalSaveSelection {
    pub(crate) target: LocalSaveTarget,
    pub(crate) owner: Option<LocalSaveOwner>,
}

#[cfg(windows)]
impl NativeLocalSaveSelection {
    pub(crate) fn confirm(
        mut target: LocalSaveTarget,
        window: &tauri::Window,
        authority: &NativeLocalSaveAuthority<'_>,
    ) -> Result<Option<Self>, &'static str> {
        use yichen_webview_native::save_dialog::{OverwriteReadback as R, SaveDialog};

        authority.check()?;
        if !target.requires_overwrite_confirmation() {
            return Ok(Some(Self { target, owner: None }));
        }
        let native = window.hwnd().map_err(|_| "file_picker.native_save_unsupported")?;
        let dialog = SaveDialog::for_window(native.0 as isize).ok_or("file_picker.native_save_unsupported")?;
        let profile = authority.scope.profile.paths().identity_directory();
        let base = profile.parent()
            .filter(|path| path.file_name().and_then(std::ffi::OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("identities")))
            .and_then(Path::parent).ok_or("file_picker.save_target_invalid")?;
        let owner = LocalSaveOwner::bind(base, profile, &authority.scope.native.owner_person_id)
            .map_err(|_| "file_picker.save_target_invalid")?;

        // Readback can be expensive and a native dialog waits for a person;
        // neither is an identity/component commit guard.
        let prior = target.observe_prior_overwrite(&owner).map_err(|_| "file_picker.effect_uncertain")?;
        authority.check()?;
        if let Some(prior) = prior {
            let state = match prior.state() {
                LocalSaveReadbackState::OriginalBytesPresent => R::Original,
                LocalSaveReadbackState::SavedBytesPresent => R::Requested,
                LocalSaveReadbackState::VerifiedOriginalCopy => R::BackupVerified,
                LocalSaveReadbackState::Uncertain => R::Unknown,
            };
            dialog.show_readback(state, prior.verified_backup());
            return Err("file_picker.effect_uncertain");
        }
        let confirmed = target.confirm_overwrite(&owner, |path| dialog.confirm_overwrite(path));
        authority.check()?;
        Ok(confirmed.then_some(Self { target, owner: Some(owner) }))
    }

    pub(crate) fn save_bytes(
        &self,
        bytes: &[u8],
        operation: &str,
        authority: &mut NativeLocalSaveAuthority<'_>,
    ) -> Result<SystemSaveFileResult, &'static str> {
        authority.check()?;
        let outcome = if let Some(owner) = &self.owner {
            self.target.overwrite_with(owner, operation, bytes.len() as u64, |stage| stage.write_all(bytes), authority)
                .unwrap_or(LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed))
        } else {
            self.target.save_new_bytes(bytes, authority)
        };
        if matches!(outcome, LocalSaveOutcome::Saved { .. }) && authority.check().is_err() {
            return Err("file_picker.effect_uncertain");
        }
        save_outcome(&self.target, bytes, outcome)
    }
}

#[cfg(all(test, windows))]
fn save_file_to_target(
    request: &SystemSaveFileRequest,
    target: &Path,
) -> Result<SystemSaveFileResult, &'static str> {
    let target = match LocalSaveTarget::from_native_dialog(target.to_path_buf(), &request.format) {
        Ok(target) => target,
        Err(failure) => return Ok(failed_save_result(failure)),
    };
    let outcome = save_bytes(&target, &request.bytes, |source, target| {
        yichen_webview_native::durable_move(source, target, false)
    });
    save_outcome(&target, &request.bytes, outcome)
}

#[cfg(windows)]
fn save_outcome(target: &LocalSaveTarget, bytes: &[u8], outcome: LocalSaveOutcome) -> Result<SystemSaveFileResult, &'static str> {
    match outcome {
        LocalSaveOutcome::Saved { .. } => {}
        LocalSaveOutcome::Failed(failure) => return Ok(failed_save_result(failure)),
        LocalSaveOutcome::EffectUncertain => return Err("file_picker.effect_uncertain"),
    }
    Ok(SystemSaveFileResult {
        status: SystemSaveFileStatus::Saved,
        display_name: Some(target.display_name().to_owned()),
        size_bytes: Some(
            u32::try_from(bytes.len()).expect("validated Save As payload fits u32"),
        ),
        failure: None,
        message_key: "system_file_picker.save_file.saved".to_owned(),
    })
}

#[cfg(not(windows))]
fn save_file_to_target(
    _request: &SystemSaveFileRequest,
    _target: &Path,
) -> Result<SystemSaveFileResult, &'static str> {
    Err("file_picker.native_save_unsupported")
}

#[cfg(not(windows))]
pub(crate) fn save_native_file_bytes(_path:&Path,_bytes:&[u8])->Result<SystemSaveFileResult,&'static str>{
    Err("file_picker.native_save_unsupported")
}

fn cancelled_save_result() -> SystemSaveFileResult {
    SystemSaveFileResult {
        status: SystemSaveFileStatus::Cancelled,
        display_name: None,
        size_bytes: None,
        failure: None,
        message_key: "system_file_picker.save_file.cancelled".to_owned(),
    }
}

fn failed_save_result(failure: SystemSaveFileFailure) -> SystemSaveFileResult {
    SystemSaveFileResult {
        status: SystemSaveFileStatus::Failed,
        display_name: None,
        size_bytes: None,
        failure: Some(failure),
        message_key: "system_file_picker.save_file.failed".to_owned(),
    }
}

fn mode_accepts(mode: SystemFilePickerMode, kind: SystemFilePickerItemKind) -> bool {
    matches!(
        (mode, kind),
        (SystemFilePickerMode::Files, SystemFilePickerItemKind::File)
            | (
                SystemFilePickerMode::Directories,
                SystemFilePickerItemKind::Directory
            )
    )
}

fn filter_accepts(
    path: &Path,
    request: &SystemFilePickerRegisterRequest,
    kind: SystemFilePickerItemKind,
) -> bool {
    if kind == SystemFilePickerItemKind::Directory || request.request.filters.is_empty() {
        return true;
    }
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    request.request.filters.iter().any(|filter| {
        filter
            .extensions
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(extension))
    })
}

fn validate_request(
    request: &CommandEnvelope<SystemFilePickerRegisterRequest>,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != SYSTEM_FILE_PICKER_REGISTER_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn validate_save_request(
    request: &CommandEnvelope<SystemSaveFileCommandRequest>,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != SYSTEM_FILE_PICKER_SAVE_FILE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn validate_named_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn failed_response<T>(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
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

fn current_time_ms() -> Result<u64, &'static str> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "file_picker.time_unavailable")?;
    u64::try_from(duration.as_millis()).map_err(|_| "file_picker.time_unavailable")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        CommandOutcome, FileReadRequest, SystemFilePickerComponentScope, SystemFilePickerFilter,
        SystemFilePickerRequest,
    };
    use yichen_files::{AllowedRootAccess, FileErrorKind, TrustedAllowedRootRegistration};

    use super::*;
    use crate::ipc::fresh_trace;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn test_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "yichen-file-picker-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("test root");
        root.canonicalize().expect("canonical root")
    }

    fn register_request(path: &Path) -> SystemFilePickerRegisterRequest {
        SystemFilePickerRegisterRequest {
            component_scope: None,
            request: SystemFilePickerRequest {
                request_id: "picker-01".to_owned(),
                mode: SystemFilePickerMode::Files,
                multiple: false,
                recursive: false,
                title: None,
                filters: vec![SystemFilePickerFilter {
                    name: "Text".to_owned(),
                    extensions: vec!["txt".to_owned()],
                }],
                purpose: "resource.import".to_owned(),
            },
            selected_paths: vec![path.to_string_lossy().into_owned()],
        }
    }

    fn component_scope(instance_id: &str) -> SystemFilePickerComponentScope {
        SystemFilePickerComponentScope {
            component_id: "yichen.music_player".to_owned(),
            instance_id: instance_id.to_owned(),
        }
    }

    fn save_request(bytes: &[u8]) -> SystemSaveFileRequest {
        SystemSaveFileRequest {
            suggested_name: "journal.txt".to_owned(),
            format: "txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            bytes: bytes.to_vec(),
        }
    }

    fn save_command(bytes: &[u8]) -> CommandEnvelope<SystemSaveFileCommandRequest> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "save-file-command-01",
            SYSTEM_FILE_PICKER_SAVE_FILE_COMMAND,
            SystemSaveFileCommandRequest {
                component_scope: None,
                file: save_request(bytes),
            },
        )
        .expect("save command")
    }

    fn read_command(
        reference_id: String,
        offset: u64,
        max_bytes: u32,
    ) -> CommandEnvelope<SystemFilePickerReadRequest> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            format!("read-file-command-{offset}"),
            SYSTEM_FILE_PICKER_READ_COMMAND,
            SystemFilePickerReadRequest {
                component_scope: None,
                read: FileReadRequest {
                    reference_id,
                    offset,
                    max_bytes,
                },
            },
        )
        .expect("read command")
    }

    fn scoped_read_command(
        reference_id: String,
        component_scope: Option<SystemFilePickerComponentScope>,
    ) -> CommandEnvelope<SystemFilePickerReadRequest> {
        let mut command = read_command(reference_id, 0, 64);
        command.payload.component_scope = component_scope;
        command
    }

    fn release_command(
        item_refs: Vec<String>,
        component_scope: Option<SystemFilePickerComponentScope>,
    ) -> CommandEnvelope<SystemFilePickerReleaseRequest> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "release-file-command-01",
            SYSTEM_FILE_PICKER_RELEASE_COMMAND,
            SystemFilePickerReleaseRequest {
                component_scope,
                item_refs,
            },
        )
        .expect("release command")
    }

    fn renew_command(
        item_refs: Vec<String>,
        component_scope: Option<SystemFilePickerComponentScope>,
    ) -> CommandEnvelope<SystemFilePickerRenewRequest> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "renew-file-command-01",
            SYSTEM_FILE_PICKER_RENEW_COMMAND,
            SystemFilePickerRenewRequest {
                component_scope,
                item_refs,
            },
        )
        .expect("renew command")
    }

    fn enumerate_command(
        directory_ref: String,
        max_items: u16,
        component_scope: Option<SystemFilePickerComponentScope>,
    ) -> CommandEnvelope<SystemFilePickerEnumerateRequest> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "enumerate-directory-command-01",
            SYSTEM_FILE_PICKER_ENUMERATE_COMMAND,
            SystemFilePickerEnumerateRequest {
                component_scope,
                directory_ref,
                recursive: false,
                extensions: vec!["mp3".to_owned()],
                max_items,
            },
        )
        .expect("enumerate command")
    }

    #[test]
    fn selected_paths_become_person_bound_expiring_references() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"notes").expect("fixture");
        let state = DesktopFilePickerState::default();
        let selection = state
            .register_at(&register_request(&file), "person-01", 1_000)
            .expect("selection");
        assert!(
            state
                .mapping_is_valid("person-01", &selection, None, 1_001)
                .expect("mapping")
        );
        assert!(
            !state
                .mapping_is_valid("person-02", &selection, None, 1_001)
                .expect("wrong person")
        );
        assert!(
            !state
                .mapping_is_valid("person-01", &selection, None, 601_000)
                .expect("expired")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn native_transfer_requires_the_selected_epoch_without_changing_legacy_reads() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"notes").expect("fixture");
        let state = DesktopFilePickerState::default();
        let now = current_time_ms().expect("time");
        let selection = state
            .register_at(&register_request(&file), "person-01", now)
            .expect("selection");
        let reference = &selection.items[0].item_ref;

        let legacy = state
            .handle_read(read_command(reference.clone(), 0, 64), Some("person-01"))
            .expect("legacy read");
        assert!(matches!(legacy.outcome, CommandOutcome::Succeeded { .. }));
        assert_eq!(
            state.resolve_native_transfer_selection(
                "person-01", "epoch-01", reference, FileReferenceKind::File, now,
            ),
            Err("file_picker.reference_scope_mismatch"),
        );
        state.bind_native_selection_epoch(&selection, "person-01", "epoch-01")
            .expect("bind current selection");
        assert_eq!(
            state.resolve_native_transfer_selection(
                "person-01", "epoch-01", reference, FileReferenceKind::File, now,
            ).expect("trusted current selection"),
            file,
        );
        for (person, epoch, at) in [
            ("person-02", "epoch-01", now),
            ("person-01", "epoch-02", now),
            ("person-01", "epoch-01", now + SELECTION_TTL_MS),
        ] {
            assert_eq!(
                state.resolve_native_transfer_selection(
                    person, epoch, reference, FileReferenceKind::File, at,
                ),
                Err("file_picker.reference_scope_mismatch"),
            );
        }
        assert_eq!(
            state.resolve_native_transfer_selection(
                "person-01", "epoch-01", reference, FileReferenceKind::Directory, now,
            ),
            Err("file_picker.selection_invalid"),
        );
        assert_eq!(
            state.bind_native_selection_epoch(&selection, "person-01", "epoch-02"),
            Err("file_picker.reference_scope_mismatch"),
        );
        let record = state.items.lock().expect("records")[reference].clone();
        assert_eq!(record.native_epoch.as_deref(), Some("epoch-01"));
        assert_eq!(record.expires_at_unix_ms, now + SELECTION_TTL_MS);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn notebook_selected_source_uses_exact_long_form_purpose() {
        for purpose in ["notebook.original_file.open", "yichen.reader.document.open"] {
            assert_eq!(selection_ttl_ms(purpose), LONG_FORM_SELECTION_TTL_MS);
        }
        for purpose in ["notebook.other", "notebook.original_file.open.other", "resource.import"] {
            assert_eq!(selection_ttl_ms(purpose), SELECTION_TTL_MS);
        }
    }

    #[test]
    fn notebook_selected_source_derived_write_uses_original_renew_and_release() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"notes").unwrap();
        let state = DesktopFilePickerState::default();
        let now = current_time_ms().unwrap();
        let mut request = register_request(&file);
        request.request.purpose = "notebook.original_file.open".into();
        let selection = state.register_at(&request, "person-01", now).unwrap();
        state.bind_native_selection_epoch(&selection, "person-01", "epoch-01").unwrap();
        let read = selection.items[0].item_ref.clone();
        let scope = FileAccessScope::new("person-01".into(), None).unwrap();
        let original = state.files.refresh_existing(&read, &scope, now).unwrap();
        assert_eq!(original.expires_at_unix_ms, Some(now + LONG_FORM_SELECTION_TTL_MS));
        let write = state.files.register_user_save_target(
            scope.clone(), &file, now, original.expires_at_unix_ms.unwrap(),
        ).unwrap();
        state.bind_derived_native_write_reference(
            &read, &write.reference_id, "person-01", "epoch-01", now,
        ).unwrap();
        assert_eq!(state.files.refresh_existing(&read, &scope, now).unwrap(), original);
        {
            let items = state.items.lock().unwrap();
            let derived = &items[&write.reference_id];
            let selected = &items[&read];
            assert_eq!(derived.selection_id, selected.selection_id);
            assert_eq!(derived.person_id, selected.person_id);
            assert_eq!(derived.native_epoch, selected.native_epoch);
            assert_eq!(derived.expires_at_unix_ms, selected.expires_at_unix_ms);
            assert!(derived.component_id.is_none() && derived.instance_id.is_none());
        }
        let references = vec![read.clone(), write.reference_id.clone()];
        let renewed = state.handle_renew(renew_command(references.clone(), None), Some("person-01"))
            .expect("original picker renew handles both references");
        let CommandOutcome::Succeeded { data } = renewed.outcome else { panic!("renew failed") };
        assert_eq!(data.renewed_item_refs, references);
        for (reference, capabilities) in [
            (&read, vec![FileReferenceCapability::Read]),
            (&write.reference_id, vec![FileReferenceCapability::Read, FileReferenceCapability::Write]),
        ] {
            let actual = state.files.refresh_existing(reference, &scope, now).unwrap();
            assert_eq!(actual.expires_at_unix_ms, Some(data.expires_at_unix_ms));
            assert_eq!(actual.capabilities, capabilities);
            assert_eq!(state.items.lock().unwrap()[reference].expires_at_unix_ms, data.expires_at_unix_ms);
        }
        let released = state.handle_release(release_command(references.clone(), None), Some("person-01"))
            .expect("original picker release handles both references");
        let CommandOutcome::Succeeded { data } = released.outcome else { panic!("release failed") };
        assert_eq!(data.released_item_refs, references);
        assert!(state.items.lock().unwrap().is_empty());
        for reference in references {
            assert_eq!(state.files.resolve(&reference, &scope, FileReferenceCapability::Read, now)
                .unwrap_err().kind(), FileErrorKind::ReferenceNotFound);
        }
        assert_eq!(fs::read(&file).unwrap(), b"notes");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn notebook_selected_source_derived_binding_rejects_invalid_ownership_and_grants() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"notes").unwrap();
        let state = DesktopFilePickerState::default();
        let now = current_time_ms().unwrap();
        let selection = state.register_at(&register_request(&file), "person-01", now).unwrap();
        state.bind_native_selection_epoch(&selection, "person-01", "epoch-01").unwrap();
        let read = &selection.items[0].item_ref;
        let scope = FileAccessScope::new("person-01".into(), None).unwrap();
        let expires_at = state.files.refresh_existing(read, &scope, now).unwrap().expires_at_unix_ms.unwrap();
        let write = state.files.register_user_save_target(scope.clone(), &file, now, expires_at).unwrap();
        for (person, epoch) in [("person-02", "epoch-01"), ("person-01", "epoch-02")] {
            assert!(state.bind_derived_native_write_reference(read, &write.reference_id, person, epoch, now).is_err());
            assert!(!state.items.lock().unwrap().contains_key(&write.reference_id));
        }
        assert!(state.bind_derived_native_write_reference(read, read, "person-01", "epoch-01", now).is_err());
        let detached = state.files.register_user_selection(scope.clone(), &file, now, expires_at).unwrap();
        assert!(state.bind_derived_native_write_reference(&detached.reference_id, &write.reference_id, "person-01", "epoch-01", now).is_err());
        assert!(state.bind_derived_native_write_reference(read, &detached.reference_id, "person-01", "epoch-01", now).is_err());
        let extended = state.files.register_user_save_target(scope.clone(), &file, now, expires_at + 1).unwrap();
        assert!(state.bind_derived_native_write_reference(read, &extended.reference_id, "person-01", "epoch-01", now).is_err());
        let prospective = state.files.register_user_save_target(scope.clone(), &root.join("not-selected.txt"), now, expires_at).unwrap();
        assert!(prospective.capabilities.contains(&FileReferenceCapability::Create));
        assert!(state.bind_derived_native_write_reference(read, &prospective.reference_id, "person-01", "epoch-01", now).is_err());
        state.bind_derived_native_write_reference(read, &write.reference_id, "person-01", "epoch-01", now).unwrap();
        assert!(state.bind_derived_native_write_reference(read, &write.reference_id, "person-01", "epoch-01", now).is_err(), "existing tracking is never overwritten");
        assert_eq!(state.items.lock().unwrap().len(), 2);
        assert_eq!(state.files.refresh_existing(read, &scope, now).unwrap().capabilities, vec![FileReferenceCapability::Read]);
        assert!(!root.join("not-selected.txt").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn notebook_selected_source_rollback_releases_only_the_bound_write() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"notes").unwrap();
        let state = DesktopFilePickerState::default();
        let now = current_time_ms().unwrap();
        let selection = state.register_at(&register_request(&file), "person-01", now).unwrap();
        state.bind_native_selection_epoch(&selection, "person-01", "epoch-01").unwrap();
        let read = &selection.items[0].item_ref;
        let scope = FileAccessScope::new("person-01".into(), None).unwrap();
        let expiry = state.files.refresh_existing(read, &scope, now).unwrap().expires_at_unix_ms.unwrap();
        let write = state.files.register_user_save_target(scope.clone(), &file, now, expiry).unwrap();
        state.bind_derived_native_write_reference(read, &write.reference_id, "person-01", "epoch-01", now).unwrap();
        for (person, epoch) in [("person-02", "epoch-01"), ("person-01", "epoch-02")] {
            assert!(state.release_bound_native_reference(&write.reference_id, person, epoch).is_err());
            state.files.resolve(&write.reference_id, &scope, FileReferenceCapability::Write, now).unwrap();
        }
        assert!(state.release_bound_native_reference(&write.reference_id, "person-01", "epoch-01").unwrap());
        assert!(!state.release_bound_native_reference(&write.reference_id, "person-01", "epoch-01").unwrap());
        assert_eq!(state.files.resolve(&write.reference_id, &scope, FileReferenceCapability::Write, now)
            .unwrap_err().kind(), FileErrorKind::ReferenceNotFound);
        state.files.resolve(read, &scope, FileReferenceCapability::Read, now).expect("original Read retained");
        assert_eq!(state.items.lock().unwrap().len(), 1);
        assert!(state.items.lock().unwrap().contains_key(read));
        state.handle_release(release_command(vec![read.clone()], None), Some("person-01")).unwrap();
        assert!(state.items.lock().unwrap().is_empty());
        assert_eq!(fs::read(&file).unwrap(), b"notes");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_selection_epoch_binding_is_atomic_and_never_borrows_component_records() {
        let root = test_root();
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        fs::write(&first, b"first").expect("first");
        fs::write(&second, b"second").expect("second");
        let state = DesktopFilePickerState::default();
        let now = current_time_ms().expect("time");
        let mut request = register_request(&first);
        request.request.multiple = true;
        request.selected_paths.push(second.to_string_lossy().into_owned());
        let selection = state.register_at(&request, "person-01", now).expect("selection");
        let second_ref = &selection.items[1].item_ref;
        {
            let mut records = state.items.lock().expect("records");
            records.get_mut(second_ref).expect("second record").component_id =
                Some("yichen.music_player".into());
        }
        assert_eq!(
            state.bind_native_selection_epoch(&selection, "person-01", "epoch-01"),
            Err("file_picker.reference_scope_mismatch"),
        );
        {
            let mut records = state.items.lock().expect("records");
            assert!(records.values().all(|record| record.native_epoch.is_none()));
            records.get_mut(second_ref).expect("second record").component_id = None;
        }
        state.bind_native_selection_epoch(&selection, "person-01", "epoch-01")
            .expect("all current records");
        state.bind_native_selection_epoch(&selection, "person-01", "epoch-01")
            .expect("same epoch is idempotent");
        let records = state.items.lock().expect("records");
        assert!(records.values().all(|record| record.native_epoch.as_deref() == Some("epoch-01")));
        assert!(records.values().all(|record| record.expires_at_unix_ms == now + SELECTION_TTL_MS));
        drop(records);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn command_requires_authentication_and_returns_no_path() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"notes").expect("fixture");
        let state = DesktopFilePickerState::default();
        let command = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "picker-command-01",
            SYSTEM_FILE_PICKER_REGISTER_COMMAND,
            register_request(&file),
        )
        .expect("command");
        let locked = state
            .handle_register(command.clone(), None)
            .expect("locked response");
        assert!(matches!(locked.outcome, CommandOutcome::Failed { .. }));

        let selected = state
            .handle_register(command, Some("person-01"))
            .expect("selected response");
        let value = serde_json::to_value(selected).expect("serialize response");
        assert!(!value.to_string().contains(file.to_string_lossy().as_ref()));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn wrong_kind_filter_and_duplicate_paths_are_rejected_atomically() {
        let root = test_root();
        let file = root.join("notes.md");
        fs::write(&file, b"notes").expect("fixture");
        let state = DesktopFilePickerState::default();
        assert_eq!(
            state.register_at(&register_request(&file), "person-01", 1_000),
            Err("file_picker.selection_invalid")
        );
        let mut duplicate = register_request(&file);
        duplicate.request.multiple = true;
        duplicate
            .selected_paths
            .push(duplicate.selected_paths[0].clone());
        assert_eq!(
            state.register_at(&duplicate, "person-01", 1_000),
            Err("file_picker.selection_invalid")
        );
        assert!(state.items.lock().expect("items").is_empty());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn multiple_selection_preserves_platform_path_order() {
        let root = test_root();
        let first = root.join("z-first.txt");
        let second = root.join("a-second.txt");
        fs::write(&first, b"first").expect("first fixture");
        fs::write(&second, b"second").expect("second fixture");
        let state = DesktopFilePickerState::default();
        let mut request = register_request(&first);
        request.request.multiple = true;
        request
            .selected_paths
            .push(second.to_string_lossy().into_owned());

        let selection = state
            .register_at(&request, "person-01", 1_000)
            .expect("ordered selection");
        let names = selection
            .items
            .iter()
            .map(|item| item.display_name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["z-first.txt", "a-second.txt"]);
        assert_eq!(selection.items[0].size_bytes, Some(5));
        assert_eq!(selection.items[1].size_bytes, Some(6));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn selected_file_bytes_are_read_only_through_the_person_scoped_reference() {
        let root = test_root();
        let file = root.join("notes.txt");
        fs::write(&file, b"bounded content").expect("fixture");
        let state = DesktopFilePickerState::default();
        let now = current_time_ms().expect("time");
        let selection = state
            .register_at(&register_request(&file), "person-01", now)
            .expect("selection");
        assert_eq!(selection.items[0].size_bytes, Some(15));
        let reference_id = selection.items[0].item_ref.clone();

        let first = state
            .handle_read(read_command(reference_id.clone(), 0, 7), Some("person-01"))
            .expect("read response");
        let CommandOutcome::Succeeded { data } = first.outcome else {
            panic!("read should succeed");
        };
        assert_eq!(data.bytes, b"bounded");
        assert!(!data.end_of_file);
        assert_eq!(
            state.handle_read(read_command(reference_id, 0, 7), Some("person-02")),
            Err("file_picker.reference_scope_mismatch")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn component_scoped_references_require_the_exact_component_instance() {
        let root = test_root();
        let file = root.join("track.mp3");
        fs::write(&file, b"audio").expect("fixture");
        let state = DesktopFilePickerState::default();
        let mut request = register_request(&file);
        request.request.filters[0].extensions = vec!["mp3".to_owned()];
        request.component_scope = Some(component_scope("music-instance-01"));
        let selection = state
            .register_at(&request, "person-01", current_time_ms().expect("time"))
            .expect("selection");
        let reference_id = selection.items[0].item_ref.clone();

        assert_eq!(
            state.handle_read(
                scoped_read_command(reference_id.clone(), None),
                Some("person-01")
            ),
            Err("file_picker.reference_scope_mismatch")
        );
        assert_eq!(
            state.handle_read(
                scoped_read_command(
                    reference_id.clone(),
                    Some(component_scope("music-instance-02")),
                ),
                Some("person-01"),
            ),
            Err("file_picker.reference_scope_mismatch")
        );
        let response = state
            .handle_read(
                scoped_read_command(reference_id, Some(component_scope("music-instance-01"))),
                Some("person-01"),
            )
            .expect("scoped read");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("scoped read must succeed");
        };
        assert_eq!(data.bytes, b"audio");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn trusted_component_reference_binding_uses_the_picker_owner_gate() {
        let root = test_root();
        let file = root.join("resource-track.mp3");
        fs::write(&file, b"audio").expect("fixture");
        let state = DesktopFilePickerState::default();
        let now = 1_000;
        let expires_at = 10_000;
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let reference = state
            .files
            .register_user_selection(scope, &file, now, expires_at)
            .expect("trusted reference");

        assert!(
            !state
                .component_owns_reference(
                    &reference.reference_id,
                    "person-01",
                    "yichen.music_player",
                    "music-instance-01",
                    now,
                )
                .expect("owner check")
        );
        state
            .bind_existing_component_reference(
                &reference.reference_id,
                "person-01",
                "yichen.music_player",
                "music-instance-01",
                expires_at,
                now,
            )
            .expect("bind reference");
        assert!(
            state
                .component_owns_reference(
                    &reference.reference_id,
                    "person-01",
                    "yichen.music_player",
                    "music-instance-01",
                    now,
                )
                .expect("owner check")
        );
        assert_eq!(
            state.bind_existing_component_reference(
                &reference.reference_id,
                "person-01",
                "yichen.music_player",
                "music-instance-02",
                expires_at,
                now,
            ),
            Err("file_picker.reference_scope_mismatch")
        );
        assert!(
            state
                .release_bound_component_reference(
                    &reference.reference_id,
                    "person-01",
                    "yichen.music_player",
                    "music-instance-01",
                )
                .expect("release reference")
        );
        assert!(
            !state
                .component_owns_reference(
                    &reference.reference_id,
                    "person-01",
                    "yichen.music_player",
                    "music-instance-01",
                    now,
                )
                .expect("owner check")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn selection_ttl_extends_only_the_current_reader_purpose() {
        assert_eq!(
            selection_ttl_ms("yichen.reader.document.open"),
            LONG_FORM_SELECTION_TTL_MS
        );
        assert_eq!(
            selection_ttl_ms("yichen.reader.folder.open"),
            LONG_FORM_SELECTION_TTL_MS
        );
        for purpose in [
            "resource.import",
            "yichen.music_player.playlist",
            "yichen.video_player.open",
        ] {
            assert_eq!(selection_ttl_ms(purpose), SELECTION_TTL_MS);
        }
    }

    #[test]
    fn release_and_renew_are_scoped_bounded_lifecycle_operations() {
        let root = test_root();
        let first = root.join("first.mp3");
        let second = root.join("second.mp3");
        fs::write(&first, b"first").expect("first fixture");
        fs::write(&second, b"second").expect("second fixture");
        let state = DesktopFilePickerState::default();
        let mut request = register_request(&first);
        request.request.multiple = true;
        request.request.purpose = "yichen.reader.document.open".to_owned();
        request.request.filters[0].extensions = vec!["mp3".to_owned()];
        request
            .selected_paths
            .push(second.to_string_lossy().into_owned());
        request.component_scope = Some(component_scope("music-instance-01"));
        let selection = state
            .register_at(&request, "person-01", current_time_ms().expect("time"))
            .expect("selection");
        let item_refs = selection
            .items
            .iter()
            .map(|item| item.item_ref.clone())
            .collect::<Vec<_>>();

        assert_eq!(
            state.handle_renew(
                renew_command(
                    item_refs.clone(),
                    Some(component_scope("music-instance-02")),
                ),
                Some("person-01"),
            ),
            Err("file_picker.reference_scope_mismatch")
        );
        let renewed = state
            .handle_renew(
                renew_command(
                    item_refs.clone(),
                    Some(component_scope("music-instance-01")),
                ),
                Some("person-01"),
            )
            .expect("renew response");
        let CommandOutcome::Succeeded { data } = renewed.outcome else {
            panic!("renew must succeed");
        };
        assert_eq!(data.renewed_item_refs, item_refs);

        assert_eq!(
            state.handle_release(
                release_command(
                    vec![item_refs[0].clone()],
                    Some(component_scope("music-instance-02")),
                ),
                Some("person-01"),
            ),
            Err("file_picker.reference_scope_mismatch")
        );
        let released = state
            .handle_release(
                release_command(
                    vec![item_refs[0].clone()],
                    Some(component_scope("music-instance-01")),
                ),
                Some("person-01"),
            )
            .expect("release response");
        let CommandOutcome::Succeeded { data } = released.outcome else {
            panic!("release must succeed");
        };
        assert_eq!(data.released_item_refs, vec![item_refs[0].clone()]);
        let repeated = state
            .handle_release(
                release_command(
                    vec![item_refs[0].clone()],
                    Some(component_scope("music-instance-01")),
                ),
                Some("person-01"),
            )
            .expect("idempotent release response");
        let CommandOutcome::Succeeded { data } = repeated.outcome else {
            panic!("repeat release must succeed");
        };
        assert!(data.released_item_refs.is_empty());
        assert!(
            state
                .component_owns_reference(
                    &item_refs[1],
                    "person-01",
                    "yichen.music_player",
                    "music-instance-01",
                    current_time_ms().expect("time"),
                )
                .expect("owner check")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn directory_scan_is_bounded_and_allows_double_dots_inside_a_name() {
        let root = test_root();
        for name in ["a.mp3", "b.mp3", "c.mp3", "d.mp3", "mix..final.mp3"] {
            fs::write(root.join(name), name.as_bytes()).expect("directory fixture");
        }
        let extensions = vec!["mp3".to_owned()];
        let (entries, truncated) =
            enumerate_directory_entries_with_limit(&root, false, &extensions, 3)
                .expect("bounded enumeration");
        assert!(truncated);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            relative_display_path(Path::new("mix..final.mp3")).expect("safe dotted name"),
            "mix..final.mp3"
        );
        assert!(relative_display_path(Path::new("../escape.mp3")).is_err());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn enumeration_rolls_back_references_when_capacity_fails_mid_batch() {
        let root = test_root();
        fs::write(root.join("a.mp3"), b"a").expect("first fixture");
        fs::write(root.join("b.mp3"), b"b").expect("second fixture");
        fs::write(root.join("filler.txt"), b"filler").expect("filler fixture");
        let state = DesktopFilePickerState::default();
        let mut directory_request = register_request(&root);
        directory_request.request.mode = SystemFilePickerMode::Directories;
        directory_request.request.filters.clear();
        directory_request.component_scope = Some(component_scope("music-instance-01"));
        let directory = state
            .register_at(
                &directory_request,
                "person-01",
                current_time_ms().expect("time"),
            )
            .expect("directory selection");
        let directory_ref = directory.items[0].item_ref.clone();
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let root_id = state
            .files
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: yichen_contracts::FileReferenceRootKind::Workspace,
                path: root.clone(),
                access: AllowedRootAccess::ReadOnly,
            })
            .expect("filler root");
        let mut filler_refs = Vec::new();
        loop {
            match state.files.issue_existing(
                &root_id,
                Path::new("filler.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: u64::MAX,
                },
                1,
            ) {
                Ok(reference) => filler_refs.push(reference.reference_id),
                Err(error) if error.kind() == FileErrorKind::ReferenceCapacityReached => break,
                Err(error) => panic!("unexpected filler error: {error:?}"),
            }
        }
        let freed = filler_refs.pop().expect("at least one filler reference");
        state.files.revoke_reference(&freed).expect("free one slot");

        assert_eq!(
            state.handle_enumerate(
                enumerate_command(directory_ref, 2, Some(component_scope("music-instance-01")),),
                Some("person-01"),
            ),
            Err("file_picker.directory_entry_invalid")
        );
        state
            .files
            .issue_existing(
                &root_id,
                Path::new("filler.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: u64::MAX,
                },
                1,
            )
            .expect("rolled-back enumeration must leave one free slot");
        assert_eq!(
            state
                .files
                .issue_existing(
                    &root_id,
                    Path::new("filler.txt"),
                    FileReferenceLifetime::Session {
                        expires_at_unix_ms: u64::MAX,
                    },
                    1,
                )
                .expect_err("registry should now be full")
                .kind(),
            FileErrorKind::ReferenceCapacityReached
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn save_file_commits_complete_bytes_and_replaces_transactionally() {
        let root = test_root();
        let target = root.join("journal.txt");
        fs::write(&target, b"old").expect("old fixture");
        let state = DesktopFilePickerState::default();
        let response = state
            .handle_save_file(
                save_command(b"new complete content"),
                Some("person-01"),
                |_| Ok(Some(target.clone())),
            )
            .expect("save response");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("save should return a successful command outcome");
        };
        assert_eq!(data.status, SystemSaveFileStatus::Saved);
        assert_eq!(data.display_name.as_deref(), Some("journal.txt"));
        assert_eq!(
            fs::read(&target).expect("saved bytes"),
            b"new complete content"
        );
        assert!(fs::read_dir(&root).expect("root entries").all(|entry| {
            !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".yichen-save-")
        }));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn save_file_transaction_creates_a_new_target_without_artifacts() {
        let root = test_root();
        let target = root.join("new-journal.txt");
        let result = save_file_to_target(&save_command(b"new content").payload.file, &target)
            .expect("transactional save");
        assert_eq!(result.status, SystemSaveFileStatus::Saved);

        assert_eq!(fs::read(&target).expect("saved bytes"), b"new content");
        assert!(save_artifacts(&root).is_empty());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn save_file_cancel_and_failure_never_return_a_local_path() {
        let root = test_root();
        let state = DesktopFilePickerState::default();
        let cancelled = state
            .handle_save_file(save_command(b"content"), Some("person-01"), |_| Ok(None))
            .expect("cancel response");
        let cancelled_json = serde_json::to_string(&cancelled).expect("serialize cancel");
        assert!(!cancelled_json.contains(root.to_string_lossy().as_ref()));

        let failed = state
            .handle_save_file(save_command(b"content"), Some("person-01"), |_| {
                Ok(Some(root.clone()))
            })
            .expect("failure response");
        let CommandOutcome::Succeeded { data } = failed.outcome else {
            panic!("operational failure should remain a typed result");
        };
        assert_eq!(data.status, SystemSaveFileStatus::Failed);
        assert_eq!(data.failure, Some(SystemSaveFileFailure::TargetInvalid));
        let failed_json = serde_json::to_string(&data).expect("serialize failure");
        assert!(!failed_json.contains(root.to_string_lossy().as_ref()));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn save_file_requires_authentication_before_opening_dialog() {
        let state = DesktopFilePickerState::default();
        let response = state
            .handle_save_file(save_command(b"content"), None, |_| {
                panic!("dialog must not open before authentication")
            })
            .expect("authentication response");
        assert!(matches!(response.outcome, CommandOutcome::Failed { .. }));
    }

    fn save_artifacts(root: &Path) -> Vec<PathBuf> {
        fs::read_dir(root)
            .expect("root entries")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".yichen-save-")
            })
            .map(|entry| entry.path())
            .collect()
    }
}
