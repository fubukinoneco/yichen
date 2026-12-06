//! A temporary standard file-picker capability whose path never leaves native.

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{
    COMPONENT_RUNTIME_MAX_ZIP_BYTES, CommandEnvelope, CommandOutcome, FILE_READ_MAX_BYTES,
    FileReadChunk, FileReadRequest, SystemFilePickerFilter, SystemFilePickerItemKind,
    SystemFilePickerMode, SystemFilePickerRegisterRequest, SystemFilePickerReleaseRequest,
    SystemFilePickerRequest,
};
use yichen_files::{FileAccessScope, FileService};

use super::{CapturedInstallationHost, INVALID};
use crate::file_picker::{
    DesktopFilePickerState, SYSTEM_FILE_PICKER_REGISTER_COMMAND, SYSTEM_FILE_PICKER_RELEASE_COMMAND,
};
use crate::ipc;

const FILE_UNAVAILABLE: &str = "mod_store.component_runtime_file_unavailable";

pub(super) fn pick_zip_bytes(
    app: &AppHandle,
    captured: &CapturedInstallationHost,
) -> Result<Option<Vec<u8>>, &'static str> {
    pick_archive_bytes(app, captured, "Import Component ZIP", "modstore.component_runtime.import", COMPONENT_RUNTIME_MAX_ZIP_BYTES as u64)
}

pub(super) fn pick_archive_bytes(app: &AppHandle, captured: &CapturedInstallationHost, title: &str, purpose: &str,
    maximum: u64) -> Result<Option<Vec<u8>>, &'static str> {
    let selected = app
        .dialog()
        .file()
        .set_title(title)
        .add_filter("ZIP", &["zip"])
        .blocking_pick_file();
    captured.require_current(app)?;
    let Some(selected) = selected else {
        return Ok(None);
    };
    let path = selected.into_path().map_err(|_| FILE_UNAVAILABLE)?;
    let path = path.to_str().ok_or(FILE_UNAVAILABLE)?.to_owned();
    let picker = app.state::<DesktopFilePickerState>();
    let response = picker.handle_register(
        native_request(
            SYSTEM_FILE_PICKER_REGISTER_COMMAND,
            SystemFilePickerRegisterRequest {
                component_scope: None,
                request: SystemFilePickerRequest {
                    request_id: format!("modstore.zip.{}", ipc::random_hex(16)?),
                    mode: SystemFilePickerMode::Files,
                    multiple: false,
                    recursive: false,
                    title: Some(title.to_owned()),
                    filters: vec![SystemFilePickerFilter {
                        name: "ZIP".to_owned(),
                        extensions: vec!["zip".to_owned()],
                    }],
                    purpose: purpose.to_owned(),
                },
                // Only the OS dialog result can reach this internal registration.
                selected_paths: vec![path],
            },
        )?,
        Some(&captured.scope.native.owner_person_id),
    )?;
    let selection = match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { .. } => return Err(FILE_UNAVAILABLE),
    };
    let refs: Vec<_> = selection
        .items
        .iter()
        .map(|item| item.item_ref.clone())
        .collect();
    let result = (|| {
        selection.validate().map_err(|_| FILE_UNAVAILABLE)?;
        captured.require_current(app)?;
        picker.bind_native_selection_epoch(
            &selection,
            &captured.scope.native.owner_person_id,
            &captured.scope.epoch,
        )?;
        if selection.items.len() != 1 {
            return Err(INVALID);
        }
        let item = &selection.items[0];
        if item.kind != SystemFilePickerItemKind::File {
            return Err(INVALID);
        }
        let size = item.size_bytes.ok_or(INVALID)?;
        if size > maximum { return Err(INVALID); }
        let registry = picker.registry();
        let scope = FileAccessScope::new(captured.scope.native.owner_person_id.clone(), None)
            .map_err(|_| FILE_UNAVAILABLE)?;
        read_bounded_zip(&item.item_ref, size, maximum, |request| {
            captured.require_current(app)?;
            FileService::new(&registry)
                .read(request, &scope, ipc::unix_time_ms()?)
                .map_err(|_| FILE_UNAVAILABLE)
        })
    })();
    // Releasing this private temporary file capability is not Task cleanup.
    // Its failure must not replace a successful read or the original read error.
    if let Ok(request) = native_request(
        SYSTEM_FILE_PICKER_RELEASE_COMMAND,
        SystemFilePickerReleaseRequest {
            component_scope: None,
            item_refs: refs,
        },
    ) {
        let _ = picker.handle_release(request, Some(&captured.scope.native.owner_person_id));
    }
    result.map(Some)
}

fn native_request<T>(command: &str, payload: T) -> Result<CommandEnvelope<T>, &'static str> {
    CommandEnvelope::new(
        ipc::fresh_trace()?,
        format!("modstore-picker.{}", ipc::random_hex(16)?),
        command,
        payload,
    )
    .map_err(|_| FILE_UNAVAILABLE)
}

fn read_bounded_zip(
    reference_id: &str,
    selected_size: u64,
    maximum: u64,
    mut read: impl FnMut(&FileReadRequest) -> Result<FileReadChunk, &'static str>,
) -> Result<Vec<u8>, &'static str> {
    if selected_size == 0 || selected_size > maximum {
        return Err(INVALID);
    }
    let size = usize::try_from(selected_size).map_err(|_| INVALID)?;
    let mut bytes = Vec::with_capacity(size);
    while bytes.len() < size {
        let request = FileReadRequest {
            reference_id: reference_id.to_owned(),
            offset: bytes.len() as u64,
            max_bytes: (size - bytes.len()).min(FILE_READ_MAX_BYTES as usize) as u32,
        };
        let chunk = read(&request)?;
        if chunk.reference_id != request.reference_id
            || chunk.offset != request.offset
            || chunk.bytes.is_empty()
            || chunk.bytes.len() > request.max_bytes as usize
        {
            return Err(FILE_UNAVAILABLE);
        }
        bytes.extend_from_slice(&chunk.bytes);
        if chunk.end_of_file {
            return if bytes.len() == size {
                Ok(bytes)
            } else {
                Err(FILE_UNAVAILABLE)
            };
        }
    }
    Err(FILE_UNAVAILABLE)
}

#[cfg(test)]
#[path = "mod_store_installation_zip_tests.rs"]
mod tests;
