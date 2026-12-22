//! Native file selection and explicit download; no model or shell execution.
use super::*;
use std::io::{Read, Seek, SeekFrom};
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::*;
use yichen_transfer::ConversationAttachmentStore;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

pub(crate) const PREPARE_COMMAND: &str = "beichen.conversation_file_prepare";
pub(crate) const DOWNLOAD_COMMAND: &str = "beichen.conversation_file_download";

// Only this desktop command accepts the old framework projection. The shared
// Personal/Server wire type and its existing callers retain their meaning.
#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum DesktopConversationFileDownloadRequest {
    Standard(NativeConversationFileDownloadRequestV1),
    Framework(FrameworkConversationImageDownloadRequest),
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum FrameworkImageScope {
    Framework,
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum FrameworkImageReference {
    Image { media_ref: ConversationMediaRefV1 },
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrameworkConversationImageDownloadRequest {
    workspace_id: String,
    #[serde(rename = "scope")]
    _scope: FrameworkImageScope,
    conversation_id: String,
    message_id: String,
    reference: FrameworkImageReference,
}

pub(crate) fn download_from_desktop(
    app: &AppHandle,
    window: &tauri::Window,
    scope: &AuthenticatedInterconnectScope,
    request: DesktopConversationFileDownloadRequest,
    main_renderer: bool,
    command_id: &str,
) -> Result<NativeConversationFileDownloadResultV1, &'static str> {
    match request {
        DesktopConversationFileDownloadRequest::Standard(request) => download(app, window, scope, &request, command_id),
        DesktopConversationFileDownloadRequest::Framework(request) if main_renderer => {
            download_framework_image(app, window, scope, request, command_id)
        }
        DesktopConversationFileDownloadRequest::Framework(_) => Err("workspace.access_denied"),
    }
}

pub(crate) fn prepare(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &NativeConversationFilePrepareRequestV1,
) -> Result<NativeConversationFilePrepareResultV1, &'static str> {
    if request.item_refs.is_empty() || request.item_refs.len() > CONVERSATION_FILE_MAX_REFERENCES {
        return Err("conversation.file_invalid");
    }
    let attachments = app.state::<ConversationAttachmentStore>();
    let now = ipc::unix_time_ms()?;
    let staged = attachments
        .stage_user_files(&scope.native.owner_person_id, &request.item_refs, now)
        .map_err(crate::map_conversation_transfer_error)?;
    let sources = attachments
        .materialize_for_sidecar(&scope.native.owner_person_id, &staged, now)
        .map_err(crate::map_conversation_transfer_error)?;
    let mut files = Vec::new();
    for (attachment, source) in staged.iter().zip(sources) {
        if attachment.size_bytes > CONVERSATION_FILE_MAX_BYTES {
            return Err("conversation.file_invalid");
        }
        let mut input =
            std::fs::File::open(&source.local_path).map_err(|_| "transfer.source_unavailable")?;
        let mut digest = Sha256::new();
        let mut buffer = [0_u8; 65_536];
        loop {
            let length = input
                .read(&mut buffer)
                .map_err(|_| "transfer.source_unavailable")?;
            if length == 0 {
                break;
            }
            digest.update(&buffer[..length]);
        }
        let reference = ConversationFileRefV1 {
            version: 1,
            file_id: attachment
                .attachment_id
                .strip_prefix("att_")
                .ok_or("conversation.file_invalid")?
                .into(),
            sha256: format!("{:x}", digest.finalize()),
            byte_length: attachment.size_bytes,
            mime_type: attachment
                .mime_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into()),
        };
        reference
            .validate()
            .map_err(|_| "conversation.file_invalid")?;
        files.push(ConversationFileAttachmentV1 {
            file_ref: reference,
            display_name: attachment.display_name.clone(),
        });
    }
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    Ok(NativeConversationFilePrepareResultV1 { version: 1, files })
}

pub(crate) struct PreparedConversationFileSource {
    file: std::fs::File,
    object: TransferObjectRef,
    length: u64,
}
impl PreparedConversationFileSource {
    pub(crate) fn new(
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        file: &ConversationFileAttachmentV1,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Self, CoreError> {
        file.validate().map_err(|_| CoreError::InvalidContract)?;
        if binding.file_ref() != Some(&file.file_ref) {
            return Err(CoreError::Conflict);
        }
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(scope)
            .map_err(|_| CoreError::Revoked)?;
        let attachments = app.state::<ConversationAttachmentStore>();
        let now = ipc::unix_time_ms().map_err(|_| CoreError::StorageUnavailable)?;
        let attachment = attachments
            .attachment(
                &scope.native.owner_person_id,
                &format!("att_{}", file.file_ref.file_id),
                now,
            )
            .map_err(|_| CoreError::SourceUnavailable)?;
        if attachment.display_name != file.display_name
            || attachment.size_bytes != file.file_ref.byte_length
            || attachment
                .mime_type
                .as_deref()
                .unwrap_or("application/octet-stream")
                != file.file_ref.mime_type
        {
            return Err(CoreError::Conflict);
        }
        let source = attachments
            .materialize_for_sidecar(&scope.native.owner_person_id, &[attachment], now)
            .map_err(|_| CoreError::SourceUnavailable)?
            .pop()
            .ok_or(CoreError::SourceUnavailable)?;
        let input =
            std::fs::File::open(source.local_path).map_err(|_| CoreError::SourceUnavailable)?;
        if input
            .metadata()
            .map_err(|_| CoreError::SourceUnavailable)?
            .len()
            != file.file_ref.byte_length
        {
            return Err(CoreError::Conflict);
        }
        Ok(Self {
            file: input,
            object: binding.object().map_err(|_| CoreError::InvalidContract)?,
            length: file.file_ref.byte_length,
        })
    }
}
impl TransferSource for PreparedConversationFileSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.length,
        })
    }
    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.object
            || offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > self.length)
        {
            return Err(CoreError::Conflict);
        }
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|_| CoreError::SourceUnavailable)?;
        let mut bytes = vec![0; length as usize];
        self.file
            .read_exact(&mut bytes)
            .map_err(|_| CoreError::SourceUnavailable)?;
        Ok(bytes)
    }
}

pub(crate) fn prepare_human_files(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    conversation: &str,
    mutation: &str,
    files: &[ConversationFileAttachmentV1],
) -> Result<(), (&'static str, bool)> {
    conversation_file_legacy_body("", files).map_err(|_| ("conversation.file_invalid", false))?;
    let now=ipc::unix_time_ms().map_err(|code|(code,false))?;
    let key=file_publication_key(workspace,conversation,mutation).map_err(|code|(code,false))?;
    let attachments=app.state::<ConversationAttachmentStore>();
    for file in files {
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope).map_err(|code|(code,false))?;
        attachments.hold_file_publication(&scope.native.owner_person_id,file,&key,now).map_err(|error|(crate::map_conversation_transfer_error(error),false))?;
    }
    let connections =
        WorkspaceConnectionStore::load(&scope.profile).map_err(|code| (code, false))?;
    if let Some(known) = connections
        .into_iter()
        .find(|known| known.workspace_id == workspace)
    {
        return match known.kind {
            WorkspaceEntryKind::Server => {
                super::conversation_media_binary_client::upload_server_files(
                    app,
                    scope,
                    known,
                    conversation,
                    mutation,
                    files,
                )
            }
            WorkspaceEntryKind::TrustedDevice => {
                let target = super::pdi_client::capture_verified_target(app, scope, workspace)
                    .map_err(|code| (code, false))?;
                super::pdi_client::upload_remote_conversation_files(
                    app,
                    scope,
                    &target,
                    conversation,
                    mutation,
                    files,
                )
            }
            _ => Err(("workspace.source_mismatch", false)),
        };
    }
    let (service, context, media_scope) =
        super::pdi::conversation_media::native_human_service(app, scope, workspace, conversation)
            .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
    for file in files {
        let binding = ConversationMediaTransferBindingV1::FileUpload {
            binding: ConversationFileUploadBindingV1 {
                version: 1,
                scope: media_scope.clone(),
                conversation_id: conversation.into(),
                publication: ConversationMediaPublicationV1::Human {
                    mutation_id: mutation.into(),
                },
                file_ref: file.file_ref.clone(),
            },
        };
        let operation_id = super::transfer_host_runtime::operation_digest(&(
            "yichen.conversation.file.upload.v1",
            &context.source_id,
            &binding,
        ))
        .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
        let ConversationMediaTransferBindingV1::FileUpload { binding: upload } = &binding else {
            return Err(("conversation.file_invalid", false));
        };
        let request = TransferEnqueueRequest {
            operation_id,
            resource: TransferResourceRequest::ConversationFileUpload {
                binding: upload.clone(),
                source: binding
                    .object()
                    .map_err(|_| ("conversation.file_invalid", false))?,
            },
            chunk_bytes: 65_536,
        };
        let mut source = PreparedConversationFileSource::new(app, scope, file, &binding)
            .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
        service
            .upload_local(
                context.clone(),
                request,
                &mut source,
                ipc::unix_time_ms().map_err(|code| (code, false))?,
            )
            .map_err(|error| {
                (
                    super::transfer_host_runtime::control_error(error),
                    error == CoreError::EffectUncertain,
                )
            })?;
    }
    Ok(())
}

fn file_publication_key(workspace:&str,conversation:&str,mutation:&str)->Result<String,&'static str> {
    super::transfer_host_runtime::operation_digest(&("conversation.native-selected-file-publication.v1",workspace,conversation,mutation))
        .map_err(super::transfer_host_runtime::control_error)
}
pub(crate) fn complete_human_file_publication(app:&AppHandle,scope:&AuthenticatedInterconnectScope,workspace:&str,conversation:&str,mutation:&str,
    files:&[ConversationFileAttachmentV1],now:u64)->Result<(),&'static str> {
    let key=file_publication_key(workspace,conversation,mutation)?;
    let attachments=app.state::<ConversationAttachmentStore>();
    for file in files {
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        attachments.complete_file_publication(&scope.native.owner_person_id,file,&key,now).map_err(crate::map_conversation_transfer_error)?;
    }Ok(())
}

fn file_metadata(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &NativeConversationFileDownloadRequestV1,
    known: Option<&KnownWorkspaceConnection>,
) -> Result<ConversationFileMetadataPageV1, &'static str> {
    let args = ConversationFileMetadataArgumentsV1 {
        conversation_id: request.conversation_id.clone(),
        message_ids: vec![request.message_id.clone()],
    };
    if let Some(known) = known {
        return match (request.scope, known.kind) {
            (ConversationFileScopeV1::Personal, WorkspaceEntryKind::TrustedDevice) => {
                let target =
                    super::pdi_client::capture_verified_target(app, scope, &request.workspace_id)?;
                let result = super::pdi_client::invoke_remote(
                    app,
                    scope,
                    &target,
                    "pdi.file_metadata_v1",
                    serde_json::to_value(args).map_err(|_| "conversation.file_invalid")?,
                    RemoteRequestEffect::ReadOnly,
                )
                .map_err(|(code, _)| {
                    if code == "workspace.not_found" {
                        "conversation.file_not_found"
                    } else {
                        code
                    }
                })?;
                serde_json::from_value(result).map_err(|_| "conversation.file_invalid")
            }
            (ConversationFileScopeV1::Server, WorkspaceEntryKind::Server) => {
                let invocation = WorkspaceRemoteCapabilityInvokeRequest {
                    workspace_id: request.workspace_id.clone(),
                    content_id: "server.conversation".into(),
                    action: CONVERSATION_FILE_METADATA_ACTION.into(),
                    effect: RemoteRequestEffect::ReadOnly,
                    idempotency_key: None,
                    arguments: serde_json::to_value(args)
                        .map_err(|_| "conversation.file_invalid")?,
                };
                let result = invoke_known_server_capability_scoped(
                    &app.state::<DesktopIdentityState>(),
                    &app.state::<DesktopInterconnectState>(),
                    known,
                    invocation,
                    scope,
                )?
                .capability_result
                .map_err(|code| {
                    if code == "remote.capability_target_not_found" {
                        "conversation.file_not_found"
                    } else {
                        code
                    }
                })?;
                serde_json::from_value(
                    result
                        .data
                        .get("metadata")
                        .cloned()
                        .ok_or("conversation.file_invalid")?,
                )
                .map_err(|_| "conversation.file_invalid")
            }
            _ => Err("workspace.source_mismatch"),
        };
    }
    let now = ipc::unix_time_ms()?;
    match request.scope {
        ConversationFileScopeV1::Personal => {
            if request.workspace_id != scope.native.personal_workspace_id {
                return Err("workspace.source_mismatch");
            }
            super::pdi::with_native_owner(app, scope, |store, principal, admission| {
                store.personal_file_metadata(
                    principal,
                    admission,
                    &args.conversation_id,
                    &args.message_ids,
                    now,
                )
            })
            .map_err(|(code, _)| {
                if code == "workspace.not_found" {
                    "conversation.file_not_found"
                } else {
                    code
                }
            })
        }
        ConversationFileScopeV1::Server => {
            let (session, store, _, _) = crate::local_server_capability::media_owner_session(
                app,
                scope,
                &request.workspace_id,
            )?;
            store
                .file_metadata(
                    &ServerConversationSessionRequest {
                        workspace_id: session.workspace_id,
                        session_id: session.session_id,
                        member_id: session.member_id,
                        session_policy_generation: session.policy_generation,
                    },
                    &args.conversation_id,
                    &args.message_ids,
                    now,
                )
                .map_err(|error| {
                    if error.kind() == yichen_server::ServerConversationErrorKind::NotFound {
                        "conversation.file_not_found"
                    } else {
                        "workspace.access_denied"
                    }
                })
        }
    }
}

fn download(
    app: &AppHandle,
    window: &tauri::Window,
    scope: &AuthenticatedInterconnectScope,
    request: &NativeConversationFileDownloadRequestV1,
    command_id: &str,
) -> Result<NativeConversationFileDownloadResultV1, &'static str> {
    let known = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|known| known.workspace_id == request.workspace_id);
    let (name, length) = match &request.reference {
        ConversationDownloadReferenceV1::File { file_ref } => {
            file_ref
                .validate()
                .map_err(|_| "conversation.file_invalid")?;
            let page = file_metadata(app, scope, request, known.as_ref())?;
            let file = page
                .messages
                .into_iter()
                .find(|row| row.message_id == request.message_id)
                .and_then(|row| {
                    row.files
                        .into_iter()
                        .find(|file| file.file_ref == *file_ref)
                })
                .ok_or("conversation.file_not_found")?;
            (file.display_name, file_ref.byte_length)
        }
        ConversationDownloadReferenceV1::Image { media_ref } => {
            media_ref
                .validate()
                .map_err(|_| "conversation.file_invalid")?;
            (image_download_name(media_ref), media_ref.byte_length)
        }
    };
    let name = std::path::Path::new(&name)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .ok_or("conversation.file_invalid")?;
    if known.is_none() {
        if let ConversationDownloadReferenceV1::File { file_ref } = &request.reference {
            // Message metadata can outlive the local source; this starts no transfer.
            // The post-dialog lookup still rechecks authority before reading bytes.
            let (service, context, source_scope) =
                super::pdi::conversation_media::native_human_service(
                    app,
                    scope,
                    &request.workspace_id,
                    &request.conversation_id,
                )
                .map_err(super::transfer_host_runtime::control_error)?;
            let binding = ConversationMediaTransferBindingV1::FileDownload {
                binding: ConversationFileDownloadBindingV1 {
                    version: 1,
                    scope: source_scope,
                    conversation_id: request.conversation_id.clone(),
                    message_id: request.message_id.clone(),
                    file_ref: file_ref.clone(),
                },
            };
            service
                .file_snapshot_for_download(&context, &binding)
                .map_err(super::transfer_host_runtime::control_error)?
                .ok_or("conversation.file_not_found")?;
        }
    }
    let Some(target) = choose_download_target(app, window, scope, name)? else {
        return Ok(cancelled_download());
    };
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    let bytes = match &request.reference {
        ConversationDownloadReferenceV1::Image { media_ref } => {
            super::conversation_media_native::read_explicit_human_image(
                app, scope, request, media_ref,
            )?
        }
        ConversationDownloadReferenceV1::File { .. } => {
            let snapshot = file_snapshot(app,scope,request)?;
            let mut bytes = Vec::with_capacity(length as usize);
            let mut offset = 0;
            while offset < length {
                let count = (length - offset).min(1_048_576) as u32;
                bytes.extend(
                    snapshot
                        .read(offset, count)
                        .map_err(super::transfer_host_runtime::control_error)?,
                );
                offset += u64::from(count);
            }
            bytes
        }
    };
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    finish_download(app, scope, &target, &bytes, length, command_id)
}

fn download_framework_image(
    app: &AppHandle,
    window: &tauri::Window,
    scope: &AuthenticatedInterconnectScope,
    request: FrameworkConversationImageDownloadRequest,
    command_id: &str,
) -> Result<NativeConversationFileDownloadResultV1, &'static str> {
    let FrameworkImageReference::Image { media_ref } = request.reference;
    let name = image_download_name(&media_ref);
    let length = media_ref.byte_length;
    let source = super::conversation_media_native::ConversationMediaPreviewOpenRequest::for_framework(
        request.workspace_id,
        request.conversation_id,
        request.message_id,
        media_ref,
    )?;
    let Some(target) = choose_download_target(app, window, scope, &name)? else {
        return Ok(cancelled_download());
    };
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let _work = app.state::<DesktopInterconnectState>().register_owned_source_work()?;
    let bytes = super::conversation_media_native::read_explicit_framework_image(app, scope, &source)?;
    identity.check_interconnect_scope(scope)?;
    finish_download(app, scope, &target, &bytes, length, command_id)
}

fn image_download_name(media: &ConversationMediaRefV1) -> String {
    let extension = media.mime_type.rsplit('/').next().unwrap_or("bin");
    format!("image-{}.{}", media.media_id, extension)
}

#[cfg(windows)]
type DownloadTarget = crate::file_picker::NativeLocalSaveSelection;
#[cfg(not(windows))]
type DownloadTarget = std::path::PathBuf;

fn choose_download_target(
    app: &AppHandle,
    window: &tauri::Window,
    scope: &AuthenticatedInterconnectScope,
    name: &str,
) -> Result<Option<DownloadTarget>, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    #[cfg(windows)]
    let file_picker = app.state::<crate::file_picker::DesktopFilePickerState>();
    #[cfg(windows)]
    let _dialog_permit = file_picker.begin_native_save_dialog()?;
    let target = app.dialog()
        .file()
        .set_parent(window)
        .set_title("保存聊天文件")
        .set_file_name(name)
        .blocking_save_file()
        .map(|target| target.into_path().map_err(|_| "file_picker.save_target_invalid"))
        .transpose()?;
    #[cfg(windows)]
    {
        let Some(target) = target else { return Ok(None); };
        let target = yichen_files::local_save::LocalSaveTarget::from_native_file_dialog(target)
            .map_err(|_| "file_picker.save_target_invalid")?;
        let authority = crate::file_picker::NativeLocalSaveAuthority::personal(&identity, scope);
        DownloadTarget::confirm(target, window, &authority)
    }
    #[cfg(not(windows))]
    { Ok(target) }
}

fn cancelled_download() -> NativeConversationFileDownloadResultV1 {
    NativeConversationFileDownloadResultV1 {
        version: 1,
        status: ConversationFileDownloadStatusV1::Cancelled,
        file_name: None,
        byte_length: None,
    }
}

fn finish_download(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &DownloadTarget,
    bytes: &[u8],
    length: u64,
    command_id: &str,
) -> Result<NativeConversationFileDownloadResultV1, &'static str> {
    if u64::try_from(bytes.len()).ok() != Some(length) { return Err("conversation.file_save_failed"); }
    #[cfg(windows)]
    let result = {
        let identity = app.state::<DesktopIdentityState>();
        let mut authority = crate::file_picker::NativeLocalSaveAuthority::personal(&identity, scope);
        target.save_bytes(bytes, &format!("conversation-file/{command_id}"), &mut authority)?
    };
    #[cfg(not(windows))]
    let _ = (app, scope, command_id);
    #[cfg(not(windows))]
    let result = crate::file_picker::save_native_file_bytes(target, bytes)?;
    if result.status != SystemSaveFileStatus::Saved {
        return Err("conversation.file_save_failed");
    }
    Ok(NativeConversationFileDownloadResultV1 {
        version: 1,
        status: ConversationFileDownloadStatusV1::Saved,
        file_name: result.display_name,
        byte_length: Some(length),
    })
}

#[cfg(test)]
mod desktop_download_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn framework_download_desktop_envelope_is_image_only_and_keeps_legacy_ids() {
        let legacy = json!({
            "workspace_id": "1".repeat(32),
            "scope": "framework",
            "conversation_id": "2".repeat(64),
            "message_id": "3".repeat(64),
            "reference": { "kind": "image", "media_ref": {
                "version": 1, "media_id": "4".repeat(32), "sha256": "5".repeat(64),
                "byte_length": 64, "mime_type": "image/png", "width": 1, "height": 1, "animated": false
            }}
        });
        assert!(serde_json::from_value::<NativeConversationFileDownloadRequestV1>(legacy.clone()).is_err());
        let DesktopConversationFileDownloadRequest::Framework(decoded) =
            serde_json::from_value(legacy.clone()).unwrap() else { panic!("wrong download owner"); };
        assert_eq!(decoded.conversation_id.len(), 64);
        assert_eq!(decoded.message_id.len(), 64);
        let FrameworkImageReference::Image { media_ref } = decoded.reference;
        assert!(super::super::conversation_media_native::ConversationMediaPreviewOpenRequest::for_framework(
            decoded.workspace_id.clone(), decoded.conversation_id, decoded.message_id.clone(), media_ref.clone()
        ).is_ok());
        assert!(super::super::conversation_media_native::ConversationMediaPreviewOpenRequest::for_framework(
            decoded.workspace_id, "1".repeat(33), decoded.message_id, media_ref
        ).is_err());

        let file_ref = json!({ "version": 1, "file_id": "4".repeat(32), "sha256": "5".repeat(64),
            "byte_length": 64, "mime_type": "image/png" });
        let mut file = legacy.clone();
        file["reference"] = json!({ "kind": "file", "file_ref": file_ref });
        assert!(serde_json::from_value::<DesktopConversationFileDownloadRequest>(file.clone()).is_err());
        for scope in ["personal", "server"] {
            file["scope"] = json!(scope);
            file["conversation_id"] = json!("2".repeat(32));
            file["message_id"] = json!("3".repeat(32));
            assert!(matches!(serde_json::from_value(file.clone()),
                Ok(DesktopConversationFileDownloadRequest::Standard(_))));
        }
        for (field, value) in [
            ("preview_id", json!("preview-cannot-be-reused")),
            ("target_path", json!("caller-may-not-supply-path")),
            ("url", json!("https://example.invalid/not-a-source")),
        ] {
            let mut forged = legacy.clone();
            forged[field] = value;
            assert!(serde_json::from_value::<DesktopConversationFileDownloadRequest>(forged).is_err());
        }
    }
}

/// Preview and explicit save share the same current message/source authority.
/// This helper performs no save dialog and creates no library/favorites copy.
pub(crate) fn file_snapshot(app:&AppHandle,scope:&AuthenticatedInterconnectScope,request:&NativeConversationFileDownloadRequestV1)
    ->Result<yichen_transfer::VerifiedConversationFileSnapshot,&'static str> {
    let ConversationDownloadReferenceV1::File {file_ref}=&request.reference else {return Err("conversation.file_invalid");};
    file_ref.validate().map_err(|_|"conversation.file_invalid")?;
    let known=WorkspaceConnectionStore::load(&scope.profile)?.into_iter().find(|known|known.workspace_id==request.workspace_id);
    let metadata=file_metadata(app,scope,request,known.as_ref())?;
    if !metadata.messages.iter().any(|row|row.message_id==request.message_id && row.files.iter().any(|file|file.file_ref==*file_ref)) {
        return Err("conversation.file_not_found");
    }
    app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
    if let Some(known)=known {
        match (request.scope,known.kind) {
            (ConversationFileScopeV1::Server,WorkspaceEntryKind::Server)=>{
                let WorkspaceInvitation::Server {server_license}=decode_invitation_code(&known.invitation_code).map_err(|_|"workspace.invitation_invalid")?
                    else {return Err("workspace.source_mismatch");};
                super::conversation_media_binary_client::download_server_file(app,scope,known,ConversationFileDownloadBindingV1 {version:1,
                    scope:PdiRelayScopeV1::Server {server_id:server_license.claims.server_id,workspace_id:request.workspace_id.clone()},
                    conversation_id:request.conversation_id.clone(),message_id:request.message_id.clone(),file_ref:file_ref.clone()})
            }
            (ConversationFileScopeV1::Personal,WorkspaceEntryKind::TrustedDevice)=>{
                let target=super::pdi_client::capture_verified_target(app,scope,&request.workspace_id)?;
                let binding=ConversationFileDownloadBindingV1 {version:1,scope:PdiRelayScopeV1::Personal {workspace_id:request.workspace_id.clone()},
                    conversation_id:request.conversation_id.clone(),message_id:request.message_id.clone(),file_ref:file_ref.clone()};
                super::pdi_client::with_remote_conversation_media_transport(app,scope,&target,|capture,exchange,current| {
                    super::conversation_media_binary_client::download_personal_file(app,capture,binding,exchange,current).map_err(|code|(code,false))
                }).map_err(|(code,_)|code)
            }
            _=>Err("workspace.source_mismatch"),
        }
    } else {
        let (service,context,source_scope)=super::pdi::conversation_media::native_human_service(app,scope,&request.workspace_id,&request.conversation_id)
            .map_err(super::transfer_host_runtime::control_error)?;
        let binding=ConversationMediaTransferBindingV1::FileDownload {binding:ConversationFileDownloadBindingV1 {version:1,scope:source_scope,
            conversation_id:request.conversation_id.clone(),message_id:request.message_id.clone(),file_ref:file_ref.clone()}};
        service.file_snapshot_for_download(&context,&binding).map_err(super::transfer_host_runtime::control_error)?.ok_or("conversation.file_not_found")
    }
}
