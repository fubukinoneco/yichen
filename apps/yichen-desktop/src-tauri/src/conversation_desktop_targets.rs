//! Explicit, owner-local desktop actions for links and message attachments.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Url, Webview};
use yichen_contracts::{
    BeichenConversationAttachment, BeichenConversationAttachmentCapability,
    BeichenConversationAttachmentPreviewOpenResult, CommandEnvelope, CommandResponseEnvelope,
    ConversationSessionAuthorityV1, ConversationSessionRefV1, TraceContext,
};
use yichen_files::exact_local_read::ExactLocalFileRead;
use yichen_transfer::{BeichenLocalAttachmentScope, ConversationAttachmentStore};

use crate::{
    DesktopBeichenState, DesktopIdentityState, DesktopLlmWorkbenchState, DesktopModeState,
    DesktopWorkspaceState, auth::AuthenticatedInterconnectScope, ipc,
};

const INVALID: &str = "conversation.desktop_target_invalid";
const DENIED: &str = "conversation.desktop_target_denied";
const UNAVAILABLE: &str = "conversation.desktop_target_unavailable";
const ATTACHMENT_DESKTOP: &str = "conversation.framework.attachment.desktop";
const MAX_PREVIEW_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum FileAction {
    Copy,
    Open,
    Reveal,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenUrl {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeAttachment {
    session: ConversationSessionRefV1,
    attachment_id: String,
    request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeAttachmentAction {
    session: ConversationSessionRefV1,
    attachment_id: String,
    request_id: String,
    action: FileAction,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkbenchAttachmentAction {
    project_id: String,
    conversation_id: String,
    attachment_id: String,
    action: FileAction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchFileDispatch {
    project_id: String,
    conversation_id: String,
    attachment_id: String,
    action: FileAction,
    admission_ref: String,
    path: PathBuf,
    name: String,
    copied: bool,
}

impl WorkbenchFileDispatch {
    fn attachment(&self) -> WorkbenchAttachmentAction {
        WorkbenchAttachmentAction {
            project_id: self.project_id.clone(),
            conversation_id: self.conversation_id.clone(),
            attachment_id: self.attachment_id.clone(),
            action: self.action,
        }
    }
}

struct WorkbenchAdmission {
    epoch: String,
    attachment: WorkbenchAttachmentAction,
    expires: Instant,
}

fn admissions() -> &'static Mutex<HashMap<String, WorkbenchAdmission>> {
    static ADMISSIONS: OnceLock<Mutex<HashMap<String, WorkbenchAdmission>>> = OnceLock::new();
    ADMISSIONS.get_or_init(Mutex::default)
}

struct AdmissionRef(String);

impl Drop for AdmissionRef {
    fn drop(&mut self) {
        if let Ok(mut records) = admissions().lock() {
            records.remove(&self.0);
        }
    }
}

fn admit_workbench(
    epoch: &str,
    attachment: &WorkbenchAttachmentAction,
) -> Result<AdmissionRef, &'static str> {
    let mut records = admissions().lock().map_err(|_| UNAVAILABLE)?;
    let now = Instant::now();
    records.retain(|_, entry| entry.expires > now);
    if records.len() >= 16 {
        return Err(UNAVAILABLE);
    }
    let reference = ipc::random_hex(16)?;
    if records.contains_key(&reference) {
        return Err(UNAVAILABLE);
    }
    records.insert(
        reference.clone(),
        WorkbenchAdmission {
            epoch: epoch.to_owned(),
            attachment: attachment.clone(),
            expires: now + Duration::from_secs(10),
        },
    );
    Ok(AdmissionRef(reference))
}

fn consume_workbench(
    epoch: &str,
    reference: &str,
    attachment: &WorkbenchAttachmentAction,
) -> Result<(), &'static str> {
    let mut records = admissions().lock().map_err(|_| UNAVAILABLE)?;
    let entry = records.get(reference).ok_or(DENIED)?;
    if entry.epoch != epoch || entry.attachment != *attachment || entry.expires <= Instant::now() {
        return Err(DENIED);
    }
    records.remove(reference);
    Ok(())
}

pub(crate) fn workbench_action_callback(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    payload: Value,
    current: impl Fn() -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    let file: WorkbenchFileDispatch = serde_json::from_value(payload).map_err(|_| INVALID)?;
    current()?;
    consume_workbench(&scope.epoch, &file.admission_ref, &file.attachment())?;
    let source = ExactLocalFileRead::capture_selected(&file.path).map_err(|_| DENIED)?;
    source
        .with_verified_path(|path| {
            current()?;
            perform_file_action(app, path, &file.name, file.copied, file.action)
        })
        .map_err(|_| DENIED)??;
    Ok(json!({"performed": true}))
}

#[tauri::command]
pub(crate) async fn conversation_framework_attachment_desktop(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<WorkbenchAttachmentAction>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    dispatch(
        app,
        caller,
        request,
        ATTACHMENT_DESKTOP,
        |app, _, scope, trace, input| {
            if ![
                &input.project_id,
                &input.conversation_id,
                &input.attachment_id,
            ]
            .into_iter()
            .all(|id| {
                id.len() == 32
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }) {
                return Err(INVALID);
            }
            let workbench = app.state::<DesktopLlmWorkbenchState>();
            workbench.ensure_person_active(&scope.native.owner_person_id)?;
            let admission = admit_workbench(&scope.epoch, &input)?;
            let mut payload = serde_json::to_value(input).map_err(|_| INVALID)?;
            payload["admission_ref"] = json!(admission.0);
            let result = workbench.native_conversation_request(
                &scope.native.owner_person_id,
                trace,
                crate::conversation_workbench::identity_payload(scope, ATTACHMENT_DESKTOP, payload),
            )?;
            if result != json!({"performed": true}) {
                return Err(UNAVAILABLE);
            }
            Ok(result)
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn beichen_conversation_attachment_read_text(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<NativeAttachment>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    dispatch(
        app,
        caller,
        request,
        "beichen.conversation_attachment_read_text",
        |app, _, scope, trace, input| {
            with_native_attachment(app, scope, trace, input, |file, public| {
                if !is_text_attachment(&public) {
                    return Err(DENIED);
                }
                let length = file.length().min(MAX_PREVIEW_BYTES) as u32;
                let bytes = if length == 0 {
                    file.verify().map_err(|_| DENIED)?;
                    Vec::new()
                } else {
                    file.read_range(0, length).map_err(|_| DENIED)?
                };
                Ok(json!({
                    "bytes_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                    "truncated": file.length() > MAX_PREVIEW_BYTES,
                }))
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn beichen_conversation_message_preview_open(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<NativeAttachment>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    dispatch(
        app,
        caller,
        request,
        "beichen.conversation_message_preview_open",
        |app, _, scope, trace, input| {
            with_native_attachment(app, scope, trace, input, |file, public| {
                file.verify().map_err(|_| DENIED)?;
                let lease = app.state::<ConversationAttachmentStore>()
                    .open_preview(&scope.native.owner_person_id, &public.attachment_id, ipc::unix_time_ms()?)
                    .map_err(|_| DENIED)?;
                let result = BeichenConversationAttachmentPreviewOpenResult {
                    url: crate::conversation_attachment_preview_url(&lease.preview_id),
                    preview_id: lease.preview_id,
                    mime_type: lease.mime_type,
                    size_bytes: lease.size_bytes,
                };
                result.validate().map_err(|_| UNAVAILABLE)?;
                serde_json::to_value(result).map_err(|_| UNAVAILABLE)
            })
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn beichen_conversation_attachment_desktop(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<NativeAttachmentAction>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    dispatch(
        app,
        caller,
        request,
        "beichen.conversation_attachment_desktop",
        |app, _, scope, trace, input| {
            let NativeAttachmentAction {
                session,
                attachment_id,
                request_id,
                action,
            } = input;
            with_native_attachment(
                app,
                scope,
                trace,
                NativeAttachment {
                    session,
                    attachment_id,
                    request_id,
                },
                |file, public| {
                    if !public
                        .capabilities
                        .contains(&BeichenConversationAttachmentCapability::SaveAs)
                    {
                        return Err(DENIED);
                    }
                    file.with_verified_path(|path| {
                        perform_file_action(app, path, &public.display_name, false, action)
                    })
                    .map_err(|_| DENIED)??;
                    Ok(json!({"performed": true}))
                },
            )
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn conversation_open_external_url(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<OpenUrl>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    dispatch(
        app,
        caller,
        request,
        "conversation.open_external_url",
        |app, caller, _, _, input| {
            let origin = caller.url().map_err(|_| DENIED)?.origin();
            let address = web_address(&input.url)?;
            if address.origin() == origin {
                return Err(DENIED);
            }
            #[cfg(windows)]
            yichen_webview_native::open_conversation_url(
                &crate::lifecycle::main_window(app).map_err(|_| UNAVAILABLE)?,
                address.as_str(),
            )?;
            #[cfg(not(windows))]
            {
                let _ = app;
                return Err(UNAVAILABLE);
            }
            #[cfg(windows)]
            Ok(json!({"performed": true}))
        },
    )
    .await
}

pub(super) async fn dispatch<T: Send + 'static>(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<T>,
    operation: &'static str,
    action: impl FnOnce(
        &AppHandle,
        &Webview,
        &AuthenticatedInterconnectScope,
        TraceContext,
        T,
    ) -> Result<Value, &'static str>
    + Send
    + 'static,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request.validate().map_err(|_| INVALID)?;
    if request.command != operation {
        return Err(INVALID);
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::standard_tasks::require_local_owner_webview(&caller, DENIED)?;
        crate::ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or(DENIED)?;
        let workspace = &scope.native.personal_workspace_id;
        app.state::<DesktopWorkspaceState>()
            .resolve_page(workspace, workspace)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| UNAVAILABLE)?;
        identity.check_interconnect_scope(&scope)?;
        let result = action(&app, &caller, &scope, trace.clone(), request.payload)?;
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| UNAVAILABLE)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

fn with_native_attachment<T>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    trace: TraceContext,
    input: NativeAttachment,
    action: impl FnOnce(ExactLocalFileRead, BeichenConversationAttachment) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    input.session.validate().map_err(|_| INVALID)?;
    let native = &scope.native;
    if input.session.authority != ConversationSessionAuthorityV1::Native
        || input.session.source_workspace_id != native.personal_workspace_id
    {
        return Err(DENIED);
    }
    let session_id = &input.session.conversation_id;
    let authority = BeichenLocalAttachmentScope::new(
        &native.owner_person_id,
        &native.personal_workspace_id,
        &native.native_principal_id,
        session_id,
    )
    .map_err(|_| DENIED)?;
    let attachments = app.state::<ConversationAttachmentStore>();
    let admitted_id = attachments.native_message_history_attachment_id(
        &authority, &scope.epoch, &input.request_id, &input.attachment_id, ipc::unix_time_ms()?,
    ).map_err(|_| DENIED)?;
    app.state::<DesktopBeichenState>().with_native_message_attachment(
        &native.owner_person_id, &native.personal_workspace_id, trace,
        json!({"session_id": session_id, "request_id": input.request_id, "attachment_id": admitted_id}),
        || {
            let (file, public) = attachments
                .resolve_admitted_native_message_attachment(
                    &authority, &scope.epoch, &input.request_id, &input.attachment_id, &admitted_id, ipc::unix_time_ms()?,
                )
                .map_err(|_| DENIED)?;
            app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
            crate::ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
            action(file, public)
        },
    )
}

pub(crate) fn web_address(raw: &str) -> Result<Url, &'static str> {
    yichen_contracts::validate_browser_url("url", raw).map_err(|_| INVALID)?;
    if raw
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte == b'\\')
    {
        return Err(INVALID);
    }
    let url = Url::parse(raw).map_err(|_| INVALID)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none_or(|host| {
            let host = host.trim_end_matches('.');
            matches!(
                host,
                "tauri.localhost" | "asset.localhost" | "ipc.localhost"
            ) || (host.starts_with("yichen-") && host.ends_with(".localhost"))
        })
    {
        return Err(DENIED);
    }
    Ok(url)
}

fn extension(path: &Path) -> Option<String> {
    path.extension()?.to_str().map(str::to_ascii_lowercase)
}

fn is_text_attachment(public: &BeichenConversationAttachment) -> bool {
    let mime = public.mime_type.as_deref().unwrap_or_default();
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json" | "application/xml" | "application/yaml"
        )
        || extension(Path::new(&public.display_name)).is_some_and(|ext| {
            matches!(
                ext.as_str(),
                "txt"
                    | "text"
                    | "md"
                    | "markdown"
                    | "csv"
                    | "tsv"
                    | "log"
                    | "json"
                    | "jsonl"
                    | "yaml"
                    | "yml"
                    | "toml"
                    | "ini"
                    | "cfg"
                    | "xml"
                    | "html"
                    | "htm"
                    | "xhtml"
                    | "url"
                    | "css"
                    | "svg"
            )
        })
}

fn association(path: &Path, display_name: &str, copied: bool) -> Result<String, &'static str> {
    if display_name.contains(['/', '\\', ':', '\0']) {
        return Err(DENIED);
    }
    let ext = extension(Path::new(display_name)).ok_or(DENIED)?;
    let allowed = matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "log"
            | "json"
            | "jsonl"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "pdf"
            | "rtf"
            | "docx"
            | "xlsx"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "tif"
            | "tiff"
            | "ico"
            | "wav"
            | "mp3"
            | "m4a"
            | "aac"
            | "flac"
            | "ogg"
            | "mp4"
            | "webm"
            | "mkv"
            | "mov"
    );
    if !allowed
        || match extension(path) {
            Some(actual) => actual != ext,
            None => !copied,
        }
    {
        return Err(DENIED);
    }
    Ok(format!(".{ext}"))
}

fn perform_file_action(
    app: &AppHandle,
    path: &Path,
    name: &str,
    copied: bool,
    action: FileAction,
) -> Result<(), &'static str> {
    #[cfg(windows)]
    {
        validate_shell_file_path(path)?;
        let owner = crate::lifecycle::main_window(app).map_err(|_| UNAVAILABLE)?;
        match action {
            FileAction::Copy => yichen_webview_native::copy_conversation_file(&owner, path),
            FileAction::Open => yichen_webview_native::open_conversation_file(
                &owner,
                path,
                &association(path, name, copied)?,
            ),
            FileAction::Reveal => yichen_platform_windows::WindowsResourceLocationOpener::new()
                .select_target(path, yichen_contracts::FileReferenceKind::File)
                .map_err(|_| UNAVAILABLE),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (app, path, name, copied, action);
        Err(UNAVAILABLE)
    }
}

#[cfg(windows)]
pub(crate) fn validate_shell_file_path(path: &Path) -> Result<(), &'static str> {
    use std::path::{Component, Prefix};

    if !path.is_absolute() || path.file_name().is_none() {
        return Err(DENIED);
    }
    // These APIs use DOS paths. Stripping a verbatim prefix must not make the
    // path resolve to a different entry through device or trailing-dot aliases.
    path.components().try_for_each(|component| match component {
        Component::Prefix(prefix)
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
        {
            Ok(())
        }
        Component::RootDir => Ok(()),
        Component::Normal(name) => {
            yichen_file_native::validate_new_name(name.to_str().ok_or(DENIED)?).map_err(|_| DENIED)
        }
        _ => Err(DENIED),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_browser_rejects_non_web_internal_and_credential_urls() {
        assert!(web_address("https://example.com/read?q=1").is_ok());
        for url in [
            "file:///C:/secret.txt",
            "javascript:alert(1)",
            "https://name:pw@example.com/",
            "http://IPC.localhost./",
            "http://yichen-attachment.localhost/id",
            "http://YICHEN-MEDIA.localhost./",
            "http://yichen-visual.localhost/",
            "https://example.com/\\path",
        ] {
            assert!(web_address(url).is_err(), "{url}");
        }
    }

    #[test]
    fn default_file_association_uses_only_matching_safe_document_types() {
        assert_eq!(
            association(Path::new("report.TxT"), "report.txt", false).as_deref(),
            Ok(".txt")
        );
        assert_eq!(
            association(Path::new("opaque"), "report.html", true).as_deref(),
            Ok(".html")
        );
        for (path, label) in [
            ("actual.exe", "report.txt"),
            ("go.lnk", "go.lnk"),
            ("go.url", "go.url"),
            ("script.js", "script.js"),
            ("script.ps1", "script.ps1"),
            ("opaque", "../report.txt"),
        ] {
            assert!(association(Path::new(path), label, true).is_err(), "{path}");
        }
    }

    #[test]
    fn workbench_dispatch_admission_is_exact_and_consumed_once() {
        let target = WorkbenchAttachmentAction {
            project_id: "project".into(),
            conversation_id: "chat".into(),
            attachment_id: "file".into(),
            action: FileAction::Copy,
        };
        let ticket = admit_workbench("owner-a", &target).unwrap();
        let other = WorkbenchAttachmentAction {
            action: FileAction::Open,
            ..target.clone()
        };
        assert!(consume_workbench("owner-b", &ticket.0, &target).is_err());
        assert!(consume_workbench("owner-a", &ticket.0, &other).is_err());
        assert!(consume_workbench("owner-a", &ticket.0, &target).is_ok());
        assert!(consume_workbench("owner-a", &ticket.0, &target).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn shell_dos_normalization_cannot_retarget_an_exact_nt_attachment() {
        assert!(validate_shell_file_path(Path::new(r"\\?\C:\Folder\my file.txt")).is_ok());
        for path in [
            r"\\?\C:\Folder.\file.txt",
            r"\\?\C:\Folder \file.txt",
            r"\\?\C:\Folder\file.txt.",
            r"\\?\C:\Folder\NUL.txt",
            r"C:\Folder\file.txt:stream",
            r"\\server\share\folder\file.txt",
        ] {
            assert!(validate_shell_file_path(Path::new(path)).is_err(), "{path}");
        }
    }
}
