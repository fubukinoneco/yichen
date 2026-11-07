use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, FileReferenceCapability, FileReferenceKind, Retryability, TraceContext,
    VISUAL_ASSET_DELETE_COMMAND, VISUAL_ASSET_DELETE_OWNER_COMMAND,
    VISUAL_ASSET_DIRECTORY_MAX_ENTRIES, VISUAL_ASSET_DIRECTORY_MAX_FILES,
    VISUAL_ASSET_DIRECTORY_MAX_TOTAL_BYTES, VISUAL_ASSET_IMPORT_COMMAND,
    VISUAL_ASSET_IMPORT_DIRECTORY_COMMAND, VISUAL_ASSET_MAX_BYTES, VisualAssetAvatarCrop,
    VisualAssetDeleteOwnerRequest,
    VisualAssetDeleteOwnerResult, VisualAssetDeleteRequest, VisualAssetDeleteResult,
    VisualAssetDescriptor, VisualAssetImportDirectoryRequest, VisualAssetImportDirectoryResult,
    VisualAssetImportRequest, VisualAssetOwnerKind,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

use crate::auth::DesktopIdentityState;
use crate::ipc::{random_hex, unix_time_ms};

#[path = "profile_avatar_image.rs"]
mod profile_avatar_image;

const STORE_VERSION: u32 = 1;
const STORED_IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "webp", "gif"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredVisualAsset {
    version: u32,
    person_id: String,
    owner_kind: VisualAssetOwnerKind,
    owner_id: String,
    asset_id: String,
    mime_type: String,
    size_bytes: u64,
    display_name: String,
    data_file: String,
    created_at_unix_ms: u64,
}

pub struct DesktopVisualAssetState {
    identities_root: PathBuf,
    registry: Arc<ControlledFileRegistry>,
}

impl DesktopVisualAssetState {
    pub fn new(
        identities_root: impl Into<PathBuf>,
        registry: Arc<ControlledFileRegistry>,
    ) -> Result<Self, &'static str> {
        let identities_root = identities_root.into();
        if !identities_root.is_absolute() {
            return Err("visual_asset.root_invalid");
        }
        fs::create_dir_all(&identities_root).map_err(|_| "visual_asset.storage_unavailable")?;
        let identities_root = identities_root
            .canonicalize()
            .map_err(|_| "visual_asset.storage_unavailable")?;
        Ok(Self {
            identities_root,
            registry,
        })
    }

    fn handle_import(
        &self,
        request: CommandEnvelope<VisualAssetImportRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<VisualAssetDescriptor>, &'static str> {
        let trace = validate_request(&request, VISUAL_ASSET_IMPORT_COMMAND)?;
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
        if request.payload.validate().is_err() {
            return failed_response(
                trace,
                command_id,
                "visual_asset.request_invalid",
                ErrorCategory::Validation,
                Retryability::Manual,
            );
        }
        let descriptor = match self.import_selected(person_id, &request.payload, unix_time_ms()?) {
            Ok(descriptor) => descriptor,
            Err(code) => {
                return failed_response(
                    trace,
                    command_id,
                    code,
                    ErrorCategory::DependencyUnavailable,
                    Retryability::Manual,
                );
            }
        };
        CommandResponseEnvelope::succeeded(trace, command_id, descriptor)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn handle_import_guarded(
        &self,
        request: CommandEnvelope<VisualAssetImportRequest>,
        person_id: Option<&str>,
        check_scope: impl Fn() -> Result<(), &'static str>,
    ) -> Result<CommandResponseEnvelope<VisualAssetDescriptor>, &'static str> {
        check_scope()?;
        let owner_kind = request.payload.owner_kind;
        let owner_id = request.payload.owner_id.clone();
        let response = self.handle_import(request, person_id)?;
        if let Err(error) = check_scope() {
            if let (Some(person_id), CommandOutcome::Succeeded { data }) =
                (person_id, &response.outcome)
            {
                // A stale import must not publish into the new login or leave a new draft asset.
                let _ = self.delete_asset(person_id, owner_kind, &owner_id, &data.asset_id);
            }
            return Err(error);
        }
        Ok(response)
    }

    fn handle_import_directory(
        &self,
        request: CommandEnvelope<VisualAssetImportDirectoryRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<VisualAssetImportDirectoryResult>, &'static str> {
        let trace = validate_request(&request, VISUAL_ASSET_IMPORT_DIRECTORY_COMMAND)?;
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
        if request.payload.validate().is_err() {
            return failed_response(
                trace,
                command_id,
                "visual_asset.request_invalid",
                ErrorCategory::Validation,
                Retryability::Manual,
            );
        }
        let result =
            match self.import_selected_directory(person_id, &request.payload, unix_time_ms()?) {
                Ok(result) => result,
                Err(code) => {
                    return failed_response(
                        trace,
                        command_id,
                        code,
                        ErrorCategory::DependencyUnavailable,
                        Retryability::Manual,
                    );
                }
            };
        CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn handle_delete(
        &self,
        request: CommandEnvelope<VisualAssetDeleteRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<VisualAssetDeleteResult>, &'static str> {
        let trace = validate_request(&request, VISUAL_ASSET_DELETE_COMMAND)?;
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
        if request.payload.validate().is_err() {
            return failed_response(
                trace,
                command_id,
                "visual_asset.request_invalid",
                ErrorCategory::Validation,
                Retryability::Manual,
            );
        }
        let deleted = self.delete_asset(
            person_id,
            request.payload.owner_kind,
            &request.payload.owner_id,
            &request.payload.asset_id,
        )?;
        CommandResponseEnvelope::succeeded(trace, command_id, VisualAssetDeleteResult { deleted })
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn handle_delete_owner(
        &self,
        request: CommandEnvelope<VisualAssetDeleteOwnerRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<VisualAssetDeleteOwnerResult>, &'static str> {
        let trace = validate_request(&request, VISUAL_ASSET_DELETE_OWNER_COMMAND)?;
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
        if request.payload.validate().is_err() {
            return failed_response(
                trace,
                command_id,
                "visual_asset.request_invalid",
                ErrorCategory::Validation,
                Retryability::Manual,
            );
        }
        let deleted_count = self.delete_owner(
            person_id,
            request.payload.owner_kind,
            &request.payload.owner_id,
        )?;
        CommandResponseEnvelope::succeeded(
            trace,
            command_id,
            VisualAssetDeleteOwnerResult { deleted_count },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn import_selected(
        &self,
        person_id: &str,
        request: &VisualAssetImportRequest,
        now_unix_ms: u64,
    ) -> Result<VisualAssetDescriptor, &'static str> {
        validate_person_id(person_id)?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "visual_asset.scope_invalid")?;
        let resolved = self
            .registry
            .resolve(
                &request.item_ref,
                &scope,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| "visual_asset.reference_rejected")?;
        if resolved.kind() != FileReferenceKind::File {
            return Err("visual_asset.file_required");
        }
        self.import_path_with_crop(
            person_id,
            request.owner_kind,
            &request.owner_id,
            resolved.as_path(),
            request.avatar_crop.as_ref(),
            now_unix_ms,
        )
    }

    fn import_selected_directory(
        &self,
        person_id: &str,
        request: &VisualAssetImportDirectoryRequest,
        now_unix_ms: u64,
    ) -> Result<VisualAssetImportDirectoryResult, &'static str> {
        validate_person_id(person_id)?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "visual_asset.scope_invalid")?;
        let resolved = self
            .registry
            .resolve(
                &request.item_ref,
                &scope,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| "visual_asset.reference_rejected")?;
        if resolved.kind() != FileReferenceKind::Directory {
            return Err("visual_asset.directory_required");
        }
        self.import_directory_path(
            person_id,
            request.owner_kind,
            &request.owner_id,
            resolved.as_path(),
            usize::from(request.max_assets),
            now_unix_ms,
        )
    }

    fn import_directory_path(
        &self,
        person_id: &str,
        owner_kind: VisualAssetOwnerKind,
        owner_id: &str,
        source: &Path,
        max_assets: usize,
        now_unix_ms: u64,
    ) -> Result<VisualAssetImportDirectoryResult, &'static str> {
        validate_person_id(person_id)?;
        validate_owner_id(owner_id)?;
        let candidates = collect_direct_child_images(source, max_assets)?;
        let mut assets = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            match self.import_path(person_id, owner_kind, owner_id, &candidate, now_unix_ms) {
                Ok(descriptor) => assets.push(descriptor),
                Err(error) => {
                    for descriptor in &assets {
                        let _ = self.delete_asset(
                            person_id,
                            owner_kind,
                            owner_id,
                            &descriptor.asset_id,
                        );
                    }
                    return Err(error);
                }
            }
        }
        let result = VisualAssetImportDirectoryResult {
            assets,
            direct_children_only: true,
        };
        result
            .validate()
            .map_err(|_| "visual_asset.directory_result_invalid")?;
        Ok(result)
    }

    fn import_path(
        &self,
        person_id: &str,
        owner_kind: VisualAssetOwnerKind,
        owner_id: &str,
        source: &Path,
        now_unix_ms: u64,
    ) -> Result<VisualAssetDescriptor, &'static str> {
        self.import_path_with_crop(person_id, owner_kind, owner_id, source, None, now_unix_ms)
    }

    fn import_path_with_crop(
        &self,
        person_id: &str,
        owner_kind: VisualAssetOwnerKind,
        owner_id: &str,
        source: &Path,
        avatar_crop: Option<&VisualAssetAvatarCrop>,
        now_unix_ms: u64,
    ) -> Result<VisualAssetDescriptor, &'static str> {
        validate_person_id(person_id)?;
        validate_owner_id(owner_id)?;
        let is_profile_avatar = owner_kind == VisualAssetOwnerKind::Global
            && owner_id == format!("profile.avatar:{person_id}");
        if avatar_crop.is_some() && !is_profile_avatar {
            return Err("visual_asset.avatar_crop_owner_invalid");
        }
        let metadata = source
            .metadata()
            .map_err(|_| "visual_asset.source_unavailable")?;
        let source_limit = if is_profile_avatar {
            profile_avatar_image::MAX_SOURCE_BYTES
        } else {
            VISUAL_ASSET_MAX_BYTES
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > source_limit {
            return Err("visual_asset.size_invalid");
        }
        let prepared = if is_profile_avatar {
            Some(profile_avatar_image::prepare(source, avatar_crop)?)
        } else {
            None
        };
        let mime_type = match &prepared {
            Some(image) => image.mime_type,
            None => sniff_image(source)?,
        };
        let size_bytes = prepared
            .as_ref()
            .map_or(metadata.len(), |image| image.bytes.len() as u64);
        let extension = extension_for_mime(mime_type);
        let asset_id = format!("visual-{}", random_hex(16)?);
        let store = self.person_store(person_id, true)?;
        let data_file = format!("{asset_id}.{extension}");
        let data_path = store.join(&data_file);
        let metadata_path = store.join(format!("{asset_id}.json"));
        let data_temporary = store.join(format!(".{asset_id}.data.tmp"));
        let metadata_temporary = store.join(format!(".{asset_id}.metadata.tmp"));
        let display_name = safe_display_name(source);

        if let Some(image) = prepared {
            write_avatar_atomically(&image.bytes, &data_temporary, &data_path)?;
        } else {
            copy_atomically(source, &data_temporary, &data_path, metadata.len())?;
        }
        if sniff_image(&data_path) != Ok(mime_type) {
            let _ = fs::remove_file(&data_path);
            return Err("visual_asset.storage_integrity");
        }
        let stored = StoredVisualAsset {
            version: STORE_VERSION,
            person_id: person_id.to_owned(),
            owner_kind,
            owner_id: owner_id.to_owned(),
            asset_id: asset_id.clone(),
            mime_type: mime_type.to_owned(),
            size_bytes,
            display_name: display_name.clone(),
            data_file,
            created_at_unix_ms: now_unix_ms,
        };
        if let Err(error) = write_json_atomically(&stored, &metadata_temporary, &metadata_path) {
            let _ = fs::remove_file(&data_path);
            return Err(error);
        }
        let descriptor = VisualAssetDescriptor {
            asset_id,
            mime_type: mime_type.to_owned(),
            size_bytes,
            display_name,
        };
        descriptor
            .validate()
            .map_err(|_| "visual_asset.metadata_invalid")?;
        Ok(descriptor)
    }

    fn delete_asset(
        &self,
        person_id: &str,
        owner_kind: VisualAssetOwnerKind,
        owner_id: &str,
        asset_id: &str,
    ) -> Result<bool, &'static str> {
        validate_person_id(person_id)?;
        validate_owner_id(owner_id)?;
        validate_asset_id(asset_id)?;
        let store = self.person_store(person_id, false)?;
        let metadata_path = store.join(format!("{asset_id}.json"));
        if !metadata_path.is_file() {
            if STORED_IMAGE_EXTENSIONS
                .iter()
                .any(|extension| store.join(format!("{asset_id}.{extension}")).is_file())
            {
                return Err("visual_asset.metadata_unavailable");
            }
            return Ok(false);
        }
        let metadata = read_metadata(&metadata_path)?;
        ensure_owner(&metadata, person_id, owner_kind, owner_id, asset_id)?;
        remove_file_if_present(&store.join(&metadata.data_file))?;
        remove_file_if_present(&metadata_path)?;
        Ok(true)
    }

    fn delete_owner(
        &self,
        person_id: &str,
        owner_kind: VisualAssetOwnerKind,
        owner_id: &str,
    ) -> Result<u32, &'static str> {
        validate_person_id(person_id)?;
        validate_owner_id(owner_id)?;
        let store = self.person_store(person_id, false)?;
        if !store.is_dir() {
            return Ok(0);
        }
        let mut deleted = 0_u32;
        for entry in fs::read_dir(&store).map_err(|_| "visual_asset.storage_unavailable")? {
            let entry = entry.map_err(|_| "visual_asset.storage_unavailable")?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let metadata = match read_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if metadata.person_id != person_id
                || metadata.owner_kind != owner_kind
                || metadata.owner_id != owner_id
            {
                continue;
            }
            remove_file_if_present(&store.join(&metadata.data_file))?;
            remove_file_if_present(&path)?;
            deleted = deleted
                .checked_add(1)
                .ok_or("visual_asset.storage_integrity")?;
        }
        Ok(deleted)
    }

    fn read_asset(
        &self,
        person_id: &str,
        asset_id: &str,
        include_body: bool,
    ) -> Result<(VisualAssetDescriptor, Vec<u8>), &'static str> {
        validate_person_id(person_id)?;
        validate_asset_id(asset_id)?;
        let store = self.person_store(person_id, false)?;
        let metadata = read_metadata(&store.join(format!("{asset_id}.json")))?;
        if metadata.version != STORE_VERSION
            || metadata.person_id != person_id
            || metadata.asset_id != asset_id
        {
            return Err("visual_asset.metadata_invalid");
        }
        let data_path = store.join(&metadata.data_file);
        let file_metadata = data_path
            .metadata()
            .map_err(|_| "visual_asset.data_unavailable")?;
        if !file_metadata.is_file()
            || file_metadata.len() != metadata.size_bytes
            || file_metadata.len() > VISUAL_ASSET_MAX_BYTES
            || sniff_image(&data_path)? != metadata.mime_type
        {
            return Err("visual_asset.storage_integrity");
        }
        let bytes = if include_body {
            fs::read(&data_path).map_err(|_| "visual_asset.data_unavailable")?
        } else {
            Vec::new()
        };
        Ok((
            VisualAssetDescriptor {
                asset_id: metadata.asset_id,
                mime_type: metadata.mime_type,
                size_bytes: metadata.size_bytes,
                display_name: metadata.display_name,
            },
            bytes,
        ))
    }

    fn person_store(&self, person_id: &str, create: bool) -> Result<PathBuf, &'static str> {
        validate_person_id(person_id)?;
        let path = self.identities_root.join(person_id).join("visual-assets");
        if create {
            fs::create_dir_all(&path).map_err(|_| "visual_asset.storage_unavailable")?;
        }
        Ok(path)
    }
}

#[tauri::command]
pub async fn visual_asset_import(
    app: AppHandle,
    request: CommandEnvelope<VisualAssetImportRequest>,
) -> Result<CommandResponseEnvelope<VisualAssetDescriptor>, &'static str> {
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let assets = app.state::<DesktopVisualAssetState>();
        let person_id = scope
            .as_ref()
            .map(|scope| scope.native.owner_person_id.as_str());
        assets.handle_import_guarded(request, person_id, || {
            if let Some(scope) = &scope {
                identity.check_interconnect_scope(scope)?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|_| "visual_asset.storage_unavailable")?
}

#[tauri::command]
pub fn visual_asset_import_directory(
    request: CommandEnvelope<VisualAssetImportDirectoryRequest>,
    identity: State<'_, DesktopIdentityState>,
    assets: State<'_, DesktopVisualAssetState>,
) -> Result<CommandResponseEnvelope<VisualAssetImportDirectoryResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    assets.handle_import_directory(request, person_id.as_deref())
}

#[tauri::command]
pub fn visual_asset_delete(
    request: CommandEnvelope<VisualAssetDeleteRequest>,
    identity: State<'_, DesktopIdentityState>,
    assets: State<'_, DesktopVisualAssetState>,
) -> Result<CommandResponseEnvelope<VisualAssetDeleteResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    assets.handle_delete(request, person_id.as_deref())
}

#[tauri::command]
pub fn visual_asset_delete_owner(
    request: CommandEnvelope<VisualAssetDeleteOwnerRequest>,
    identity: State<'_, DesktopIdentityState>,
    assets: State<'_, DesktopVisualAssetState>,
) -> Result<CommandResponseEnvelope<VisualAssetDeleteOwnerResult>, &'static str> {
    let person_id = identity.authenticated_person_id()?;
    assets.handle_delete_owner(request, person_id.as_deref())
}

pub fn visual_asset_protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let webview_label = context.webview_label().to_owned();
    let app = context.app_handle().clone();
    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        responder.respond(protocol_response(&webview_label, &app, request));
    }));
}

fn protocol_response(
    webview_label: &str,
    app: &AppHandle,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method, StatusCode, header};

    if webview_label != "main" {
        return protocol_error(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return tauri::http::Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(Vec::new())
            .unwrap_or_else(|_| protocol_error(StatusCode::INTERNAL_SERVER_ERROR));
    }
    let asset_id = request.uri().path().trim_matches('/');
    if validate_asset_id(asset_id).is_err() {
        return protocol_error(StatusCode::NOT_FOUND);
    }
    let identity = app.state::<DesktopIdentityState>();
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        _ => return protocol_error(StatusCode::UNAUTHORIZED),
    };
    let assets = app.state::<DesktopVisualAssetState>();
    let include_body = request.method() == Method::GET;
    let (descriptor, body) = match assets.read_asset(&person_id, asset_id, include_body) {
        Ok(value) => value,
        Err(_) => return protocol_error(StatusCode::NOT_FOUND),
    };
    tauri::http::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, descriptor.mime_type)
        .header(header::CONTENT_LENGTH, descriptor.size_bytes.to_string())
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline")
        .body(body)
        .unwrap_or_else(|_| protocol_error(StatusCode::INTERNAL_SERVER_ERROR))
}

fn protocol_error(status: tauri::http::StatusCode) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Vec::new())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

fn write_avatar_atomically(
    bytes: &[u8],
    temporary: &Path,
    target: &Path,
) -> Result<(), &'static str> {
    if bytes.is_empty() || bytes.len() as u64 > VISUAL_ASSET_MAX_BYTES {
        return Err("visual_asset.size_invalid");
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
        .map_err(|_| "visual_asset.storage_unavailable")?;
    let result = (|| {
        output
            .write_all(bytes)
            .map_err(|_| "visual_asset.storage_unavailable")?;
        output
            .sync_all()
            .map_err(|_| "visual_asset.storage_unavailable")?;
        drop(output);
        fs::rename(temporary, target).map_err(|_| "visual_asset.storage_unavailable")
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn copy_atomically(
    source: &Path,
    temporary: &Path,
    target: &Path,
    expected_size: u64,
) -> Result<(), &'static str> {
    let mut input = File::open(source).map_err(|_| "visual_asset.source_unavailable")?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
        .map_err(|_| "visual_asset.storage_unavailable")?;
    let result = (|| {
        let copied = std::io::copy(&mut input, &mut output)
            .map_err(|_| "visual_asset.storage_unavailable")?;
        if copied != expected_size || copied > VISUAL_ASSET_MAX_BYTES {
            return Err("visual_asset.storage_integrity");
        }
        output
            .sync_all()
            .map_err(|_| "visual_asset.storage_unavailable")?;
        fs::rename(temporary, target).map_err(|_| "visual_asset.storage_unavailable")
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn write_json_atomically(
    value: &StoredVisualAsset,
    temporary: &Path,
    target: &Path,
) -> Result<(), &'static str> {
    let bytes = serde_json::to_vec(value).map_err(|_| "visual_asset.metadata_invalid")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
        .map_err(|_| "visual_asset.storage_unavailable")?;
    let result = (|| {
        file.write_all(&bytes)
            .map_err(|_| "visual_asset.storage_unavailable")?;
        file.sync_all()
            .map_err(|_| "visual_asset.storage_unavailable")?;
        fs::rename(temporary, target).map_err(|_| "visual_asset.storage_unavailable")
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn read_metadata(path: &Path) -> Result<StoredVisualAsset, &'static str> {
    let bytes = fs::read(path).map_err(|_| "visual_asset.metadata_unavailable")?;
    if bytes.len() > 16 * 1024 {
        return Err("visual_asset.metadata_invalid");
    }
    let metadata = serde_json::from_slice::<StoredVisualAsset>(&bytes)
        .map_err(|_| "visual_asset.metadata_invalid")?;
    validate_stored_metadata(&metadata)?;
    Ok(metadata)
}

fn validate_stored_metadata(metadata: &StoredVisualAsset) -> Result<(), &'static str> {
    validate_person_id(&metadata.person_id)?;
    validate_owner_id(&metadata.owner_id)?;
    validate_asset_id(&metadata.asset_id)?;
    VisualAssetDescriptor {
        asset_id: metadata.asset_id.clone(),
        mime_type: metadata.mime_type.clone(),
        size_bytes: metadata.size_bytes,
        display_name: metadata.display_name.clone(),
    }
    .validate()
    .map_err(|_| "visual_asset.metadata_invalid")?;
    let expected_data_file = format!(
        "{}.{}",
        metadata.asset_id,
        extension_for_mime(&metadata.mime_type)
    );
    if metadata.version != STORE_VERSION || metadata.data_file != expected_data_file {
        return Err("visual_asset.metadata_invalid");
    }
    Ok(())
}

fn sniff_image(path: &Path) -> Result<&'static str, &'static str> {
    let mut file = File::open(path).map_err(|_| "visual_asset.source_unavailable")?;
    let mut bytes = [0_u8; 12];
    let size = file
        .read(&mut bytes)
        .map_err(|_| "visual_asset.source_unavailable")?;
    let bytes = &bytes[..size];
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Ok("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok("image/gif");
    }
    Err("visual_asset.content_invalid")
}

fn collect_direct_child_images(
    source: &Path,
    max_assets: usize,
) -> Result<Vec<PathBuf>, &'static str> {
    if max_assets == 0 || max_assets > usize::from(VISUAL_ASSET_DIRECTORY_MAX_FILES) {
        return Err("visual_asset.directory_capacity_invalid");
    }
    let root = source
        .canonicalize()
        .map_err(|_| "visual_asset.source_unavailable")?;
    let root_metadata =
        fs::symlink_metadata(&root).map_err(|_| "visual_asset.source_unavailable")?;
    if !root_metadata.is_dir() || root_metadata.file_type().is_symlink() {
        return Err("visual_asset.directory_required");
    }

    let mut candidates = Vec::new();
    let mut total_bytes = 0_u64;
    let mut entries = 0_usize;
    for entry in fs::read_dir(&root).map_err(|_| "visual_asset.source_unavailable")? {
        let entry = entry.map_err(|_| "visual_asset.source_unavailable")?;
        entries = entries
            .checked_add(1)
            .ok_or("visual_asset.directory_entry_limit")?;
        if entries > VISUAL_ASSET_DIRECTORY_MAX_ENTRIES {
            return Err("visual_asset.directory_entry_limit");
        }
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|_| "visual_asset.source_unavailable")?;
        if !file_type.is_file() || file_type.is_symlink() || !has_supported_image_extension(&path) {
            continue;
        }
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| "visual_asset.source_unavailable")?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.len() == 0
            || metadata.len() > VISUAL_ASSET_MAX_BYTES
        {
            continue;
        }
        if !matches!(
            sniff_image(&path),
            Ok(mime_type) if extension_matches_mime(&path, mime_type)
        ) {
            continue;
        }
        let canonical = path
            .canonicalize()
            .map_err(|_| "visual_asset.source_unavailable")?;
        if canonical.parent() != Some(root.as_path()) {
            return Err("visual_asset.directory_path_invalid");
        }
        total_bytes = total_bytes
            .checked_add(metadata.len())
            .ok_or("visual_asset.directory_total_size_invalid")?;
        if total_bytes > VISUAL_ASSET_DIRECTORY_MAX_TOTAL_BYTES {
            return Err("visual_asset.directory_total_size_invalid");
        }
        candidates.push(canonical);
    }
    candidates.sort_by(|left, right| {
        safe_display_name(left)
            .to_lowercase()
            .cmp(&safe_display_name(right).to_lowercase())
            .then_with(|| left.cmp(right))
    });
    if candidates.is_empty() {
        return Err("visual_asset.directory_empty");
    }
    if candidates.len() > max_assets && max_assets != 1 {
        return Err("visual_asset.directory_capacity_exceeded");
    }
    if max_assets == 1 {
        candidates.truncate(1);
    }
    Ok(candidates)
}

fn has_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif"
            )
        })
}

fn extension_matches_mime(path: &Path, mime_type: &str) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    matches!(
        (extension.to_ascii_lowercase().as_str(), mime_type),
        ("png", "image/png")
            | ("jpg" | "jpeg", "image/jpeg")
            | ("webp", "image/webp")
            | ("gif", "image/gif")
    )
}

fn extension_for_mime(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "bin",
    }
}

fn safe_display_name(path: &Path) -> String {
    let source = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("image");
    let mut value = String::new();
    for character in source.chars().filter(|character| !character.is_control()) {
        if value.len() + character.len_utf8() > 255 {
            break;
        }
        value.push(character);
    }
    if value.is_empty() {
        "image".to_owned()
    } else {
        value
    }
}

fn remove_file_if_present(path: &Path) -> Result<(), &'static str> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("visual_asset.storage_unavailable"),
    }
}

fn ensure_owner(
    metadata: &StoredVisualAsset,
    person_id: &str,
    owner_kind: VisualAssetOwnerKind,
    owner_id: &str,
    asset_id: &str,
) -> Result<(), &'static str> {
    if metadata.version != STORE_VERSION
        || metadata.person_id != person_id
        || metadata.owner_kind != owner_kind
        || metadata.owner_id != owner_id
        || metadata.asset_id != asset_id
    {
        return Err("visual_asset.owner_mismatch");
    }
    Ok(())
}

fn validate_person_id(value: &str) -> Result<(), &'static str> {
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("visual_asset.person_invalid")
    }
}

fn validate_owner_id(value: &str) -> Result<(), &'static str> {
    if !value.is_empty()
        && value.len() <= 320
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        Ok(())
    } else {
        Err("visual_asset.owner_invalid")
    }
}

fn validate_asset_id(value: &str) -> Result<(), &'static str> {
    let suffix = value
        .strip_prefix("visual-")
        .ok_or("visual_asset.identity_invalid")?;
    if suffix.len() == 32
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err("visual_asset.identity_invalid")
    }
}

fn validate_request<T>(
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    const PERSON: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "yichen-visual-assets-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(path.join("identities").join(PERSON))
                .expect("create test identities");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn profile_avatar_background_import_rejects_stale_login_and_cleans_only_new_asset() {
        use std::cell::Cell;

        let root = TestRoot::new();
        let source = root.0.join("avatar.png");
        image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 0]))
            .save(&source)
            .expect("fixture");
        let registry = Arc::new(ControlledFileRegistry::default());
        let state = DesktopVisualAssetState::new(root.0.join("identities"), Arc::clone(&registry))
            .expect("state");
        let owner = format!("profile.avatar:{PERSON}");
        let old = state
            .import_path(PERSON, VisualAssetOwnerKind::Global, &owner, &source, 10)
            .expect("old avatar");
        let now = unix_time_ms().expect("clock");
        let selected = registry
            .register_user_selections(
                FileAccessScope::new(PERSON.to_owned(), None).expect("scope"),
                &[source.canonicalize().expect("source")],
                now,
                now + 60_000,
            )
            .expect("opaque selection");
        let request = || {
            CommandEnvelope::new(
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                "avatar-import-1",
                VISUAL_ASSET_IMPORT_COMMAND,
                VisualAssetImportRequest {
                    owner_kind: VisualAssetOwnerKind::Global,
                    owner_id: owner.clone(),
                    item_ref: selected[0].reference_id.clone(),
                    avatar_crop: Some(VisualAssetAvatarCrop {
                        source_width: 3,
                        source_height: 2,
                        x: 1,
                        y: 0,
                        size: 2,
                    }),
                },
            )
            .expect("request")
        };
        assert_eq!(
            state
                .handle_import_guarded(request(), Some(PERSON), || Err(
                    "remote.request_context_changed"
                ))
                .err(),
            Some("remote.request_context_changed")
        );
        let checks = Cell::new(0);
        let result = state.handle_import_guarded(request(), Some(PERSON), || {
            checks.set(checks.get() + 1);
            if checks.get() == 1 {
                Ok(())
            } else {
                Err("remote.request_context_changed")
            }
        });
        assert_eq!(result.err(), Some("remote.request_context_changed"));
        assert_eq!(
            checks.get(),
            2,
            "scope checked before and after background work"
        );
        assert!(state.read_asset(PERSON, &old.asset_id, true).is_ok());
        assert_eq!(
            fs::read_dir(state.person_store(PERSON, false).expect("store"))
                .expect("assets")
                .count(),
            2,
            "only the old avatar remains"
        );
        let success = state
            .handle_import_guarded(request(), Some(PERSON), || Ok(()))
            .expect("current scope");
        assert!(matches!(success.outcome, CommandOutcome::Succeeded { .. }));
    }

    #[test]
    fn profile_avatar_crop_stays_owner_scoped_and_keeps_old_assets_on_source_change() {
        let root = TestRoot::new();
        let source = root.0.join("avatar.png");
        image::RgbaImage::from_fn(6, 4, |x, _| {
            if x < 3 {
                image::Rgba([220, 10, 20, 255])
            } else {
                image::Rgba([20, 30, 230, 128])
            }
        })
        .save(&source)
        .expect("source fixture");
        let original = fs::read(&source).expect("original bytes");
        let registry = Arc::new(ControlledFileRegistry::default());
        let state = DesktopVisualAssetState::new(root.0.join("identities"), Arc::clone(&registry))
            .expect("state");
        let owner = format!("profile.avatar:{PERSON}");
        let old = state
            .import_path(PERSON, VisualAssetOwnerKind::Global, &owner, &source, 10)
            .expect("uncropped legacy avatar");
        let selected = registry
            .register_user_selections(
                FileAccessScope::new(PERSON.to_owned(), None).expect("scope"),
                &[source.canonicalize().expect("source")],
                10,
                1_000,
            )
            .expect("opaque selection");
        let request = VisualAssetImportRequest {
            owner_kind: VisualAssetOwnerKind::Global,
            owner_id: owner.clone(),
            item_ref: selected[0].reference_id.clone(),
            avatar_crop: Some(VisualAssetAvatarCrop {
                source_width: 6,
                source_height: 4,
                x: 4,
                y: 1,
                size: 2,
            }),
        };
        let cropped = state
            .import_selected(PERSON, &request, 20)
            .expect("selected avatar crop");
        assert_eq!(cropped.mime_type, "image/png");
        let (_, cropped_bytes) = state
            .read_asset(PERSON, &cropped.asset_id, true)
            .expect("managed cropped avatar");
        let output = image::load_from_memory(&cropped_bytes)
            .expect("cropped output")
            .to_rgba8();
        assert_eq!(output.dimensions(), (512, 512));
        assert_eq!(output.get_pixel(256, 256).0, [20, 30, 230, 128]);
        assert_eq!(fs::read(&source).expect("source untouched"), original);

        for (owner_kind, owner_id) in [
            (VisualAssetOwnerKind::Global, "desktop".to_owned()),
            (VisualAssetOwnerKind::Instance, owner),
            (
                VisualAssetOwnerKind::Global,
                format!("profile.avatar:{}", "b".repeat(64)),
            ),
        ] {
            let rejected = VisualAssetImportRequest {
                owner_kind,
                owner_id,
                ..request.clone()
            };
            assert_eq!(
                state.import_selected(PERSON, &rejected, 21).err(),
                Some("visual_asset.avatar_crop_owner_invalid")
            );
        }
        assert_eq!(
            state
                .import_selected(&"b".repeat(64), &request, 22)
                .err(),
            Some("visual_asset.reference_rejected")
        );
        image::RgbaImage::from_pixel(4, 6, image::Rgba([0, 255, 0, 255]))
            .save(&source)
            .expect("changed source dimensions");
        assert_eq!(
            state.import_selected(PERSON, &request, 23).err(),
            Some("profile.avatar_crop_source_mismatch")
        );
        assert_eq!(
            state
                .read_asset(PERSON, &old.asset_id, true)
                .expect("legacy avatar survives")
                .1,
            original
        );
        assert_eq!(
            state
                .read_asset(PERSON, &cropped.asset_id, true)
                .expect("previous crop survives")
                .1,
            cropped_bytes
        );
        assert_eq!(
            fs::read_dir(state.person_store(PERSON, false).expect("store"))
                .expect("assets")
                .count(),
            4,
            "failed imports leave only the two existing assets"
        );
    }

    #[test]
    fn profile_avatar_opaque_import_compresses_and_isolates_failures() {
        use image::{ImageEncoder, Rgba, RgbaImage};

        let root = TestRoot::new();
        let source = root.0.join("large.png");
        let mut seed = 17u32;
        let pixels = RgbaImage::from_fn(2400, 1800, |x, y| {
            let mut rgba = [0; 4];
            for channel in &mut rgba {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *channel = seed as u8;
            }
            if x < 100 && y < 100 {
                rgba[3] = 0;
            }
            Rgba(rgba)
        });
        let mut original = Vec::new();
        image::codecs::png::PngEncoder::new(&mut original)
            .write_image(pixels.as_raw(), 2400, 1800, image::ExtendedColorType::Rgba8)
            .expect("encode synthetic noise");
        drop(pixels);
        assert!(original.len() as u64 > VISUAL_ASSET_MAX_BYTES);
        fs::write(&source, &original).expect("write synthetic source");
        let registry = Arc::new(ControlledFileRegistry::default());
        let state = DesktopVisualAssetState::new(root.0.join("identities"), Arc::clone(&registry))
            .expect("visual state");
        let owner = format!("profile.avatar:{PERSON}");
        assert_eq!(
            state
                .import_path(PERSON, VisualAssetOwnerKind::Global, "desktop", &source, 10)
                .err(),
            Some("visual_asset.size_invalid")
        );
        assert_eq!(
            state
                .import_path(
                    PERSON,
                    VisualAssetOwnerKind::Global,
                    "profile.avatar:foreign",
                    &source,
                    10
                )
                .err(),
            Some("visual_asset.size_invalid")
        );
        let selected = registry
            .register_user_selections(
                FileAccessScope::new(PERSON.to_owned(), None).expect("scope"),
                &[source.canonicalize().expect("source")],
                10,
                1_000,
            )
            .expect("opaque selection");
        let request = VisualAssetImportRequest {
            owner_kind: VisualAssetOwnerKind::Global,
            owner_id: owner.clone(),
            item_ref: selected[0].reference_id.clone(),
            avatar_crop: None,
        };
        let descriptor = state
            .import_selected(PERSON, &request, 20)
            .expect("compress selected avatar");
        assert!(descriptor.size_bytes <= VISUAL_ASSET_MAX_BYTES);
        let (_, managed) = state
            .read_asset(PERSON, &descriptor.asset_id, true)
            .expect("managed avatar");
        assert_eq!(managed.len() as u64, descriptor.size_bytes);
        let decoded = image::load_from_memory(&managed).expect("decode actual output");
        assert_eq!((decoded.width(), decoded.height()), (2048, 1536));
        assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 0);
        assert_eq!(
            fs::read(&source).expect("original"),
            original,
            "never rewrite source"
        );

        fs::write(&source, &managed).expect("replace fixture with compliant image");
        let normal = state
            .import_selected(PERSON, &request, 21)
            .expect("normal avatar");
        assert_eq!(
            state
                .read_asset(PERSON, &normal.asset_id, true)
                .expect("normal bytes")
                .1,
            managed
        );
        fs::write(&source, b"not a decodable image").expect("bad fixture");
        assert!(state.import_selected(PERSON, &request, 22).is_err());
        assert_eq!(
            state
                .read_asset(PERSON, &descriptor.asset_id, true)
                .expect("old avatar survives")
                .1,
            managed
        );
        assert_eq!(
            fs::read_dir(state.person_store(PERSON, false).expect("store"))
                .expect("assets")
                .count(),
            4
        );
        assert!(
            state
                .import_selected(&"b".repeat(64), &request, 23)
                .is_err(),
            "opaque refs remain owner scoped"
        );
        let oversized = File::create(&source).expect("create sparse fixture");
        oversized
            .set_len(profile_avatar_image::MAX_SOURCE_BYTES + 1)
            .expect("bound fixture");
        assert_eq!(
            state.import_selected(PERSON, &request, 24).err(),
            Some("visual_asset.size_invalid")
        );
    }

    #[test]
    fn imported_image_survives_the_source_file_and_enforces_owner() {
        let root = TestRoot::new();
        let source = root.0.join("source.png");
        fs::write(
            &source,
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4],
        )
        .expect("write source");
        let state = DesktopVisualAssetState::new(
            root.0.join("identities"),
            Arc::new(ControlledFileRegistry::default()),
        )
        .expect("visual state");
        let descriptor = state
            .import_path(PERSON, VisualAssetOwnerKind::Global, "desktop", &source, 10)
            .expect("import image");
        fs::remove_file(source).expect("remove source");
        let (_, bytes) = state
            .read_asset(PERSON, &descriptor.asset_id, true)
            .expect("read managed image");
        assert_eq!(bytes.len() as u64, descriptor.size_bytes);
        assert!(
            state
                .delete_asset(
                    PERSON,
                    VisualAssetOwnerKind::Global,
                    "another-owner",
                    &descriptor.asset_id,
                )
                .is_err()
        );
        assert!(
            state
                .delete_asset(
                    PERSON,
                    VisualAssetOwnerKind::Global,
                    "desktop",
                    &descriptor.asset_id,
                )
                .expect("delete managed image")
        );
    }

    #[test]
    fn opaque_picker_reference_is_copied_into_the_identity_cache() {
        let root = TestRoot::new();
        let source = root.0.join("selected.png");
        fs::write(
            &source,
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 5, 6, 7, 8],
        )
        .expect("write source");
        let registry = Arc::new(ControlledFileRegistry::default());
        let scope = FileAccessScope::new(PERSON.to_owned(), None).expect("scope");
        let references = registry
            .register_user_selections(
                scope,
                &[source.canonicalize().expect("canonical source")],
                10,
                1_000,
            )
            .expect("register selection");
        let state = DesktopVisualAssetState::new(root.0.join("identities"), Arc::clone(&registry))
            .expect("visual state");
        let descriptor = state
            .import_selected(
                PERSON,
                &VisualAssetImportRequest {
                    owner_kind: VisualAssetOwnerKind::Global,
                    owner_id: "desktop".to_owned(),
                    item_ref: references[0].reference_id.clone(),
                    avatar_crop: None,
                },
                20,
            )
            .expect("import selected image");
        fs::remove_file(source).expect("remove selected source");

        let (_, bytes) = state
            .read_asset(PERSON, &descriptor.asset_id, true)
            .expect("read cached image");
        assert_eq!(bytes.len() as u64, descriptor.size_bytes);
    }

    #[test]
    fn selected_directory_imports_only_valid_direct_children_into_the_cache() {
        let root = TestRoot::new();
        let selected = root.0.join("selected-images");
        let nested = selected.join("nested");
        fs::create_dir_all(&nested).expect("create selected directory");
        fs::write(
            selected.join("02-image.png"),
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4],
        )
        .expect("write png");
        fs::write(
            selected.join("01-animation.gif"),
            [b'G', b'I', b'F', b'8', b'9', b'a', 1, 2, 3, 4, 5, 6],
        )
        .expect("write gif");
        fs::write(selected.join("fake.png"), b"not an image").expect("write fake image");
        fs::write(
            nested.join("ignored.png"),
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 9, 8, 7, 6],
        )
        .expect("write nested image");

        let registry = Arc::new(ControlledFileRegistry::default());
        let scope = FileAccessScope::new(PERSON.to_owned(), None).expect("scope");
        let references = registry
            .register_user_selections(
                scope,
                &[selected.canonicalize().expect("canonical directory")],
                10,
                1_000,
            )
            .expect("register directory selection");
        let state = DesktopVisualAssetState::new(root.0.join("identities"), Arc::clone(&registry))
            .expect("visual state");
        let result = state
            .import_selected_directory(
                PERSON,
                &VisualAssetImportDirectoryRequest {
                    owner_kind: VisualAssetOwnerKind::Instance,
                    owner_id: "component:journal".to_owned(),
                    item_ref: references[0].reference_id.clone(),
                    max_assets: 4,
                },
                20,
            )
            .expect("import selected directory");

        assert!(result.direct_children_only);
        assert_eq!(result.assets.len(), 2);
        assert_eq!(result.assets[0].display_name, "01-animation.gif");
        assert_eq!(result.assets[0].mime_type, "image/gif");
        assert_eq!(result.assets[1].display_name, "02-image.png");
        fs::remove_dir_all(&selected).expect("remove original directory");
        for descriptor in result.assets {
            let (cached, bytes) = state
                .read_asset(PERSON, &descriptor.asset_id, true)
                .expect("read cached directory image");
            assert_eq!(cached, descriptor);
            assert!(!bytes.is_empty());
        }
    }

    #[test]
    fn directory_import_fails_without_qualified_direct_child_images() {
        let root = TestRoot::new();
        let selected = root.0.join("empty-selection");
        fs::create_dir_all(selected.join("nested")).expect("create directory");
        fs::write(selected.join("notes.txt"), b"not an image").expect("write text");
        fs::write(
            selected.join("nested").join("nested.png"),
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4],
        )
        .expect("write nested image");

        assert_eq!(
            collect_direct_child_images(&selected, 4),
            Err("visual_asset.directory_empty")
        );
    }

    #[test]
    fn single_image_directory_import_uses_the_first_sorted_valid_image() {
        let root = TestRoot::new();
        let selected = root.0.join("too-many-images");
        fs::create_dir_all(&selected).expect("create directory");
        for name in ["one.gif", "two.gif"] {
            fs::write(
                selected.join(name),
                [b'G', b'I', b'F', b'8', b'9', b'a', 1, 2, 3, 4, 5, 6],
            )
            .expect("write gif");
        }
        let state = DesktopVisualAssetState::new(
            root.0.join("identities"),
            Arc::new(ControlledFileRegistry::default()),
        )
        .expect("visual state");
        let imported = state
            .import_directory_path(
                PERSON,
                VisualAssetOwnerKind::Global,
                "desktop",
                &selected,
                1,
                10,
            )
            .expect("import first image");
        assert_eq!(imported.assets.len(), 1);
        assert_eq!(imported.assets[0].display_name, "one.gif");
        let store = state.person_store(PERSON, false).expect("person store");
        assert!(store.exists());
    }

    #[test]
    fn invalid_image_content_is_not_copied() {
        let root = TestRoot::new();
        let source = root.0.join("fake.png");
        fs::write(&source, b"not an image").expect("write invalid source");
        let state = DesktopVisualAssetState::new(
            root.0.join("identities"),
            Arc::new(ControlledFileRegistry::default()),
        )
        .expect("visual state");
        assert!(
            state
                .import_path(
                    PERSON,
                    VisualAssetOwnerKind::Instance,
                    "component:journal",
                    &source,
                    10,
                )
                .is_err()
        );
    }

    #[test]
    fn tampered_metadata_cannot_escape_the_managed_cache() {
        let root = TestRoot::new();
        let source = root.0.join("source.png");
        fs::write(
            &source,
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4],
        )
        .expect("write source");
        let state = DesktopVisualAssetState::new(
            root.0.join("identities"),
            Arc::new(ControlledFileRegistry::default()),
        )
        .expect("visual state");
        let descriptor = state
            .import_path(PERSON, VisualAssetOwnerKind::Global, "desktop", &source, 10)
            .expect("import image");
        let sentinel = root.0.join("sentinel.txt");
        fs::write(&sentinel, b"keep").expect("write sentinel");
        let store = state.person_store(PERSON, false).expect("person store");
        let metadata_path = store.join(format!("{}.json", descriptor.asset_id));
        let mut metadata = serde_json::from_slice::<serde_json::Value>(
            &fs::read(&metadata_path).expect("read metadata"),
        )
        .expect("parse metadata");
        metadata["data_file"] = serde_json::Value::String("../../sentinel.txt".to_owned());
        fs::write(
            &metadata_path,
            serde_json::to_vec(&metadata).expect("encode metadata"),
        )
        .expect("tamper metadata");

        assert!(
            state
                .delete_asset(
                    PERSON,
                    VisualAssetOwnerKind::Global,
                    "desktop",
                    &descriptor.asset_id,
                )
                .is_err()
        );
        assert_eq!(fs::read(sentinel).expect("sentinel remains"), b"keep");
    }

    #[test]
    fn deletion_reports_an_orphaned_data_file_instead_of_claiming_success() {
        let root = TestRoot::new();
        let source = root.0.join("source.png");
        fs::write(
            &source,
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4],
        )
        .expect("write source");
        let state = DesktopVisualAssetState::new(
            root.0.join("identities"),
            Arc::new(ControlledFileRegistry::default()),
        )
        .expect("visual state");
        let descriptor = state
            .import_path(PERSON, VisualAssetOwnerKind::Global, "desktop", &source, 10)
            .expect("import image");
        let store = state.person_store(PERSON, false).expect("person store");
        fs::remove_file(store.join(format!("{}.json", descriptor.asset_id)))
            .expect("remove metadata");

        assert_eq!(
            state.delete_asset(
                PERSON,
                VisualAssetOwnerKind::Global,
                "desktop",
                &descriptor.asset_id,
            ),
            Err("visual_asset.metadata_unavailable")
        );
        assert!(store.join(format!("{}.png", descriptor.asset_id)).is_file());
    }

    #[test]
    fn desktop_csp_allows_the_managed_visual_protocol_for_saved_images() {
        let config = serde_json::from_str::<serde_json::Value>(include_str!("../tauri.conf.json"))
            .expect("tauri config");
        let csp = config["app"]["security"]["csp"]
            .as_str()
            .expect("string CSP");
        assert!(csp.contains("yichen-visual:"));
        assert!(csp.contains("http://yichen-visual.localhost"));
    }
}
