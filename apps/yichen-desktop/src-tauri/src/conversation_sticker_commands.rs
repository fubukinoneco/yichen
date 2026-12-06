use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime, Webview};
use yichen_contracts::{
    BeichenConversationAttachment, BeichenConversationAttachmentPreviewOpenResult, CommandEnvelope,
    CommandResponseEnvelope, ConversationContentAttachmentV1, FileReferenceKind,
};
use yichen_files::FileAccessScope;
use yichen_transfer::ConversationAttachmentStore;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::conversation_sticker_library::{
    ConversationStickerLibraryState, INVALID, StickerItem, StickerLibrary, StickerQueryResult,
    normalize_tags, validate_id,
};
use crate::file_picker::DesktopFilePickerState;
use crate::ipc_caller::is_main_renderer;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerQueryRequest {
    #[serde(default)]
    query: String,
    #[serde(default = "query_limit")]
    limit: u32,
    #[serde(default)]
    offset: u32,
}

fn query_limit() -> u32 {
    30
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerImportRequest {
    item_ref: String,
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerUpdateRequest {
    id: String,
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerSelection {
    id: String,
}

#[derive(Serialize)]
pub(crate) struct StickerDeleteResult {
    deleted: bool,
}

#[derive(Serialize)]
pub(crate) struct StickerStageResult {
    attachment: BeichenConversationAttachment,
    content_attachment: ConversationContentAttachmentV1,
}

#[derive(Serialize)]
pub(crate) struct StickerPreviewResult {
    #[serde(flatten)]
    preview: BeichenConversationAttachmentPreviewOpenResult,
    attachment_id: String,
}

fn validate<T, R: Runtime>(
    caller: &Webview<R>,
    request: &CommandEnvelope<T>,
    command: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if !is_main_renderer(caller) {
        return Err("conversation.sticker.local_window_required");
    }
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    Ok(())
}

fn scope(app: &AppHandle) -> Result<AuthenticatedInterconnectScope, &'static str> {
    app.state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")
}

fn with_library<R>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    action: impl FnOnce(&mut StickerLibrary) -> Result<R, &'static str>,
) -> Result<R, &'static str> {
    let state = app.state::<ConversationStickerLibraryState>();
    let _lock = state.lock()?;
    app.state::<DesktopIdentityState>()
        .with_current_interconnect_scope(scope, |profile| {
            let mut library = StickerLibrary::open(profile.paths().personal_workspace_directory())?;
            action(&mut library)
        })
}

fn reply<T, R: Serialize>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: CommandEnvelope<T>,
    result: R,
) -> Result<CommandResponseEnvelope<R>, &'static str> {
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    let trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn archive_sticker(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    id: &str,
) -> Result<StickerStageResult, &'static str> {
    validate_id(id)?;
    with_library(app, scope, |library| {
        let snapshot = library.snapshot(&scope.native.owner_person_id, id)?;
        let now = crate::ipc::unix_time_ms()?;
        let access = FileAccessScope::new(scope.native.owner_person_id.clone(), None)
            .map_err(|_| INVALID)?;
        let registry = app.state::<DesktopFilePickerState>().registry();
        let reference = registry
            .register_user_selection(
                access.clone(),
                &snapshot.path,
                now,
                now.saturating_add(60_000),
            )
            .map_err(|_| "conversation.sticker.source_unavailable")?;
        let result = app
            .state::<ConversationAttachmentStore>()
            .prepare_registered_media(
                &scope.native.owner_person_id,
                &reference.reference_id,
                &snapshot.attachment_id,
                &snapshot.content.display_name,
                &snapshot.content.media_ref,
                Some(snapshot.content.metadata.clone()),
                now,
            );
        let _ = registry.revoke_references(std::slice::from_ref(&reference.reference_id), &access);
        Ok(StickerStageResult {
            attachment: result.map_err(crate::map_conversation_transfer_error)?,
            content_attachment: snapshot.content,
        })
    })
}

#[tauri::command]
pub(crate) async fn conversation_sticker_query(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<StickerQueryRequest>,
) -> Result<CommandResponseEnvelope<StickerQueryResult>, &'static str> {
    validate(&caller, &request, "conversation.sticker_query")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = scope(&app)?;
        let result = with_library(&app, &scope, |library| {
            library.query(
                &request.payload.query,
                request.payload.limit,
                request.payload.offset,
            )
        })?;
        reply(&app, &scope, request, result)
    })
    .await
    .map_err(|_| "conversation.sticker.worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn conversation_sticker_import(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<StickerImportRequest>,
) -> Result<CommandResponseEnvelope<StickerItem>, &'static str> {
    validate(&caller, &request, "conversation.sticker_import")?;
    let tags = normalize_tags(&request.payload.tags)?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = scope(&app)?;
        let identity = app.state::<DesktopIdentityState>();
        let path = app
            .state::<DesktopFilePickerState>()
            .resolve_native_transfer_selection(
                &scope.native.owner_person_id,
                &scope.epoch,
                &request.payload.item_ref,
                FileReferenceKind::File,
                crate::ipc::unix_time_ms()?,
            )?;
        let decoded = app
            .state::<ConversationStickerLibraryState>()
            .prepare_import(
                scope.profile.paths().personal_workspace_directory(),
                &path,
                &|| identity.check_interconnect_scope(&scope).is_ok(),
            )?;
        let result = with_library(&app, &scope, |library| {
            library.import(decoded, &tags, crate::ipc::unix_time_ms()?)
        })?;
        reply(&app, &scope, request, result)
    })
    .await
    .map_err(|_| "conversation.sticker.worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn conversation_sticker_update(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<StickerUpdateRequest>,
) -> Result<CommandResponseEnvelope<StickerItem>, &'static str> {
    validate(&caller, &request, "conversation.sticker_update")?;
    validate_id(&request.payload.id)?;
    let tags = normalize_tags(&request.payload.tags)?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = scope(&app)?;
        let result = with_library(&app, &scope, |library| {
            library.update(&request.payload.id, &tags)
        })?;
        reply(&app, &scope, request, result)
    })
    .await
    .map_err(|_| "conversation.sticker.worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn conversation_sticker_delete(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<StickerSelection>,
) -> Result<CommandResponseEnvelope<StickerDeleteResult>, &'static str> {
    validate(&caller, &request, "conversation.sticker_delete")?;
    validate_id(&request.payload.id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = scope(&app)?;
        with_library(&app, &scope, |library| library.delete(&request.payload.id))?;
        reply(&app, &scope, request, StickerDeleteResult { deleted: true })
    })
    .await
    .map_err(|_| "conversation.sticker.worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn conversation_sticker_stage(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<StickerSelection>,
) -> Result<CommandResponseEnvelope<StickerStageResult>, &'static str> {
    validate(&caller, &request, "conversation.sticker_stage")?;
    validate_id(&request.payload.id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = scope(&app)?;
        let result = archive_sticker(&app, &scope, &request.payload.id)?;
        reply(&app, &scope, request, result)
    })
    .await
    .map_err(|_| "conversation.sticker.worker_unavailable")?
}

#[tauri::command]
pub(crate) async fn conversation_sticker_preview_open(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<StickerSelection>,
) -> Result<CommandResponseEnvelope<StickerPreviewResult>, &'static str> {
    validate(&caller, &request, "conversation.sticker_preview_open")?;
    validate_id(&request.payload.id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = scope(&app)?;
        let prepared = archive_sticker(&app, &scope, &request.payload.id)?;
        let store = app.state::<ConversationAttachmentStore>();
        let lease = store
            .open_preview(
                &scope.native.owner_person_id,
                &prepared.attachment.attachment_id,
                crate::ipc::unix_time_ms()?,
            )
            .map_err(crate::map_conversation_transfer_error)?;
        if let Err(code) = app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)
        {
            let _ = store.release_preview(&scope.native.owner_person_id, &lease.preview_id);
            return Err(code);
        }
        let result = StickerPreviewResult {
            preview: BeichenConversationAttachmentPreviewOpenResult {
                url: crate::conversation_attachment_preview_url(&lease.preview_id),
                preview_id: lease.preview_id.clone(),
                mime_type: lease.mime_type,
                size_bytes: lease.size_bytes,
            },
            attachment_id: prepared.attachment.attachment_id,
        };
        match reply(&app, &scope, request, result) {
            Ok(response) => Ok(response),
            Err(code) => {
                let _ = store.release_preview(&scope.native.owner_person_id, &lease.preview_id);
                Err(code)
            }
        }
    })
    .await
    .map_err(|_| "conversation.sticker.worker_unavailable")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sticker_commands_only_accept_main_renderer_and_exact_local_command() {
        let app = tauri::test::mock_app();
        let (main, child) = crate::ipc_caller::mock_main_with_child(&app);
        let trace = yichen_contracts::TraceContext::root("a".repeat(32), "b".repeat(16))
            .expect("valid trace");
        let request = |command: &str| {
            CommandEnvelope::new(trace.clone(), "sticker-test", command, ())
                .expect("valid request")
        };
        let wrong_command = request("beichen.conversation_meme_stage");
        for action in [
            "query",
            "import",
            "update",
            "delete",
            "stage",
            "preview_open",
        ] {
            let command = format!("conversation.sticker_{action}");
            let request = request(&command);
            assert_eq!(validate(main.as_ref(), &request, &command), Ok(()));
            assert_eq!(
                validate(&child, &request, &command),
                Err("conversation.sticker.local_window_required")
            );
            assert_eq!(
                validate(main.as_ref(), &wrong_command, &command),
                Err("desktop.invalid_command_name")
            );
        }
    }

    #[test]
    fn sticker_commands_reject_browser_paths_authority_and_original_variant() {
        let import = json!({"item_ref":"managed-reference","tags":["happy"]});
        assert!(serde_json::from_value::<StickerImportRequest>(import.clone()).is_ok());
        for key in [
            "path",
            "data_base64",
            "person_id",
            "workspace_id",
            "authority",
            "original",
        ] {
            let mut forged = import.clone();
            forged[key] = json!("forged");
            assert!(
                serde_json::from_value::<StickerImportRequest>(forged).is_err(),
                "{key}"
            );
        }
        let selected = json!({"id":"a".repeat(32)});
        assert!(serde_json::from_value::<StickerSelection>(selected.clone()).is_ok());
        let mut original = selected;
        original["variant"] = json!("original");
        assert!(serde_json::from_value::<StickerSelection>(original).is_err());
        let query: StickerQueryRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!((query.limit, query.offset), (30, 0));
        assert!(query.query.is_empty());
    }
}
