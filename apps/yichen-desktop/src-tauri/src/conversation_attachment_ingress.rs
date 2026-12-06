use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, Webview, WebviewEvent};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{
    BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES, BeichenConversationAttachment,
    CONVERSATION_MEDIA_MAX_BYTES, CommandEnvelope, CommandResponseEnvelope,
    ConversationContentAttachmentV1,
};
use yichen_transfer::ConversationAttachmentStore;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::DesktopBeichenState;
use crate::{ipc, ipc_caller::is_main_renderer, map_conversation_transfer_error};

const CLIPBOARD_COMMAND: &str = "conversation.clipboard_image.prepare";
pub(crate) const WORKBENCH_SELECT: &str = "conversation.framework.attachment.select";
const SELECTION_INVALID: &str = "conversation.framework.attachment_selection_invalid";
const SELECTION_EXPIRED: &str = "conversation.framework.attachment_selection_expired";
const SELECTION_LIMIT: &str = "conversation.framework.attachment_selection_limit";
pub(crate) const SELECTION_BUSY: &str = "conversation.framework.attachment_selection_busy";
const CLIPBOARD_INVALID: &str = "conversation.clipboard_image_invalid";
const DROP_EVENT: &str = "yichen://conversation-file-drop";
const DROP_TTL: Duration = Duration::from_secs(15);
const MAX_SELECTION_FILES: usize = 4;
const MAX_ACTIVE_SHORTCUTS: usize = 4;

pub(crate) fn workbench_selection_failure_code(is_selection: bool, code: &str) -> Option<&'static str> {
    if !is_selection {
        return None;
    }
    [
        SELECTION_INVALID,
        SELECTION_EXPIRED,
        SELECTION_LIMIT,
        SELECTION_BUSY,
        "conversation.framework.attachment_selection_timed_out",
        "conversation.framework.attachment_selection_pending",
        "conversation.framework.attachment_selection_conflict",
    ]
    .into_iter()
    .find(|known| *known == code)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipboardImage {
    mime_type: String,
    bytes_base64: String,
}

impl ClipboardImage {
    fn validate_encoding(&self, max_bytes: u64) -> Result<(), &'static str> {
        if !matches!(
            self.mime_type.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) {
            return Err(CLIPBOARD_INVALID);
        }
        if self.bytes_base64.len() > (max_bytes as usize).div_ceil(3) * 4 {
            return Err("beichen.attachment_too_large");
        }
        Ok(())
    }

    fn decode(&self, max_bytes: u64) -> Result<Vec<u8>, &'static str> {
        self.validate_encoding(max_bytes)?;
        let bytes = STANDARD
            .decode(&self.bytes_base64)
            .map_err(|_| CLIPBOARD_INVALID)?;
        if bytes.is_empty() {
            return Err(CLIPBOARD_INVALID);
        }
        if bytes.len() as u64 > max_bytes {
            return Err("beichen.attachment_too_large");
        }
        Ok(bytes)
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ClipboardDestination {
    Message,
    Beichen { session_id: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClipboardPrepareRequest {
    destination: ClipboardDestination,
    image: ClipboardImage,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ClipboardPrepareResult {
    Message {
        attachment: ConversationContentAttachmentV1,
    },
    Beichen {
        attachment: BeichenConversationAttachment,
    },
}

#[tauri::command]
pub(crate) async fn conversation_clipboard_image_prepare(
    app: AppHandle,
    webview: Webview,
    request: CommandEnvelope<ClipboardPrepareRequest>,
) -> Result<CommandResponseEnvelope<ClipboardPrepareResult>, &'static str> {
    if !is_main_renderer(&webview) || request.command != CLIPBOARD_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let beichen = app.state::<DesktopBeichenState>();
        let beichen_session = match &request.payload.destination {
            ClipboardDestination::Message => None,
            ClipboardDestination::Beichen { session_id } => {
                request
                    .payload
                    .image
                    .validate_encoding(BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES)?;
                if session_id.is_empty()
                    || session_id.len() > 128
                    || !session_id.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err("beichen.conversation_session_invalid");
                }
                beichen.validate_native_attachment_session(
                    &scope.native.owner_person_id,
                    &scope.native.personal_workspace_id,
                    session_id,
                    trace.clone(),
                )?;
                Some(beichen.try_normal_profile_read(&scope.native.owner_person_id)?)
            }
        };
        let max_bytes = if beichen_session.is_some() {
            BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES
        } else {
            CONVERSATION_MEDIA_MAX_BYTES
        };
        let store = app.state::<ConversationAttachmentStore>();
        let now = ipc::unix_time_ms()?;
        let (cached, image) = stage_image(
            &identity,
            &scope,
            &store,
            request.payload.image,
            max_bytes,
            now,
        )?;
        let result = match request.payload.destination {
            ClipboardDestination::Message => ClipboardPrepareResult::Message { attachment: image },
            ClipboardDestination::Beichen { .. } => {
                ClipboardPrepareResult::Beichen { attachment: cached }
            }
        };
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| CLIPBOARD_INVALID)?
}

fn stage_image(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    store: &ConversationAttachmentStore,
    clipboard: ClipboardImage,
    max_bytes: u64,
    now: u64,
) -> Result<
    (
        BeichenConversationAttachment,
        ConversationContentAttachmentV1,
    ),
    &'static str,
> {
    let bytes = clipboard.decode(max_bytes)?;
    identity.check_interconnect_scope(scope)?;
    let person = &scope.native.owner_person_id;
    let attachment = store
        .stage_clipboard_image(person, &clipboard.mime_type, &bytes, now)
        .map_err(map_conversation_transfer_error)?;
    let result = (|| {
        let image = store
            .prepare_selected_image(person, &attachment, now)
            .map_err(map_conversation_transfer_error)?;
        let cached = store
            .attachment(person, &attachment.attachment_id, now)
            .map_err(map_conversation_transfer_error)?;
        identity.check_interconnect_scope(scope)?;
        Ok((cached, image))
    })();
    if result.is_err() {
        let _ = store.discard(person, &attachment.attachment_id, now);
    }
    result
}

#[derive(Clone, PartialEq, Eq)]
struct ScopeKey {
    person: String,
    epoch: String,
}

impl From<&AuthenticatedInterconnectScope> for ScopeKey {
    fn from(scope: &AuthenticatedInterconnectScope) -> Self {
        Self {
            person: scope.native.owner_person_id.clone(),
            epoch: scope.epoch.clone(),
        }
    }
}

struct DropOffer {
    id: String,
    scope: ScopeKey,
    expires: Instant,
    paths: Option<Vec<PathBuf>>,
}

struct SelectionClaim {
    scope: ScopeKey,
    project_id: String,
    conversation_id: String,
    request_id: String,
    limit: usize,
    input: SelectionInput,
}

enum SelectionInput {
    Paths(Vec<PathBuf>),
    Clipboard(ClipboardImage),
}

#[derive(Default)]
pub(crate) struct ConversationAttachmentIngress {
    drop_offer: Mutex<Option<DropOffer>>,
    claims: Mutex<BTreeMap<String, SelectionClaim>>,
}

#[derive(Clone, Serialize)]
struct FileDropEvent {
    drop_ref: String,
    x: f64,
    y: f64,
}

pub(crate) fn receive_webview_drop(webview: &Webview, event: &WebviewEvent) {
    let WebviewEvent::DragDrop(DragDropEvent::Drop { paths, position }) = event else {
        return;
    };
    if !is_main_renderer(webview) || paths.is_empty() {
        return;
    }
    let Ok(scale) = webview.window_ref().scale_factor() else {
        return;
    };
    let Ok(Some(scope)) = webview
        .state::<DesktopIdentityState>()
        .try_authenticated_interconnect_scope()
    else {
        return;
    };
    let Ok(drop_ref) = ipc::random_hex(16) else {
        return;
    };
    let ingress = webview.state::<ConversationAttachmentIngress>();
    let Ok(mut slot) = ingress.drop_offer.lock() else {
        return;
    };
    // Keep OS paths in native memory; renderer coordinates only select the receiving composer.
    *slot = Some(DropOffer {
        id: drop_ref.clone(),
        scope: (&scope).into(),
        expires: Instant::now() + DROP_TTL,
        paths: (paths.len() <= MAX_SELECTION_FILES).then(|| paths.clone()),
    });
    drop(slot);
    let position = position.to_logical::<f64>(scale);
    let _ = webview.emit_to(
        tauri::EventTarget::webview(webview.label()),
        DROP_EVENT,
        FileDropEvent {
            drop_ref,
            x: position.x,
            y: position.y,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(epoch: &str) -> ScopeKey {
        ScopeKey {
            person: "owner".into(),
            epoch: epoch.into(),
        }
    }

    #[test]
    fn workbench_selection_failure_projection_is_exact_and_operation_scoped() {
        for code in [
            SELECTION_INVALID,
            SELECTION_EXPIRED,
            SELECTION_LIMIT,
            SELECTION_BUSY,
            "conversation.framework.attachment_selection_timed_out",
            "conversation.framework.attachment_selection_pending",
            "conversation.framework.attachment_selection_conflict",
        ] {
            assert_eq!(workbench_selection_failure_code(true, code), Some(code));
            assert_eq!(workbench_selection_failure_code(false, code), None);
            assert_eq!(workbench_selection_failure_code(true, &format!("{code}: private")), None);
            assert_eq!(workbench_selection_failure_code(true, &format!("{code}_extra")), None);
        }
        assert_eq!(workbench_selection_failure_code(true, "sidecar.host_request_timed_out"), None);
    }

    #[test]
    fn only_current_native_drop_ref_can_be_consumed_once() {
        let broker = ConversationAttachmentIngress::default();
        let id = "a".repeat(32);
        let path = std::env::temp_dir().join("os-dropped.txt");
        *broker.drop_offer.lock().unwrap() = Some(DropOffer {
            id: id.clone(),
            scope: key("current"),
            expires: Instant::now() + DROP_TTL,
            paths: Some(vec![path.clone()]),
        });
        assert_eq!(
            broker.take_drop(&id, &key("prior"), 4).unwrap_err(),
            SELECTION_EXPIRED
        );
        assert_eq!(
            broker
                .take_drop(&"b".repeat(32), &key("current"), 4)
                .unwrap_err(),
            SELECTION_EXPIRED
        );
        assert_eq!(
            broker.take_drop(&id, &key("current"), 4).unwrap(),
            vec![path]
        );
        assert_eq!(
            broker.take_drop(&id, &key("current"), 4).unwrap_err(),
            SELECTION_EXPIRED
        );
        *broker.drop_offer.lock().unwrap() = Some(DropOffer {
            id: id.clone(),
            scope: key("current"),
            expires: Instant::now(),
            paths: None,
        });
        assert_eq!(
            broker.take_drop(&id, &key("current"), 4).unwrap_err(),
            SELECTION_EXPIRED
        );
    }

    #[test]
    fn a_shortcut_cannot_be_retargeted_and_never_accepts_a_renderer_path() {
        let broker = ConversationAttachmentIngress::default();
        let reference = "a".repeat(32);
        let project = "b".repeat(32);
        let conversation = "c".repeat(32);
        let request_id = "d".repeat(32);
        let forged = json!({"project_id":project,"conversation_id":conversation,"request_id":request_id,
            "limit":1,"shortcut":{"kind":"drop","drop_ref":reference,"paths":["I:/private.txt"]}});
        assert!(serde_json::from_value::<ShortcutRequest>(forged).is_err());
        broker.claims.lock().unwrap().insert(
            reference.clone(),
            SelectionClaim {
                scope: key("epoch"),
                project_id: project.clone(),
                conversation_id: conversation.clone(),
                request_id: request_id.clone(),
                limit: 1,
                input: SelectionInput::Paths(vec![]),
            },
        );
        let mut req = NativeSelection {
            project_id: project,
            conversation_id: "e".repeat(32),
            limit: 1,
            request_id: Some(request_id),
            shortcut_ref: Some(reference),
        };
        assert!(matches!(
            broker.take_bound(key("epoch"), &req),
            Err(SELECTION_EXPIRED)
        ));
        req.conversation_id = conversation;
        assert!(matches!(
            broker.take_bound(key("prior"), &req),
            Err(SELECTION_EXPIRED)
        ));
        assert!(matches!(
            broker.take_bound(key("epoch"), &req),
            Ok(SelectionInput::Paths(_))
        ));
        assert!(matches!(
            broker.take_bound(key("epoch"), &req),
            Err(SELECTION_EXPIRED)
        ));
    }

    #[test]
    fn clipboard_command_rejects_active_formats_and_checks_decoded_size() {
        let mut image = ClipboardImage {
            mime_type: "image/svg+xml".into(),
            bytes_base64: "YWJj".into(),
        };
        assert_eq!(image.decode(3).unwrap_err(), CLIPBOARD_INVALID);
        image.mime_type = "image/png".into();
        assert_eq!(image.decode(2).unwrap_err(), "beichen.attachment_too_large");
        assert_eq!(image.decode(3).unwrap(), b"abc");
        image.bytes_base64 = "not base64".into();
        assert_eq!(image.decode(30).unwrap_err(), CLIPBOARD_INVALID);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortcutRequest {
    project_id: String,
    conversation_id: String,
    request_id: String,
    limit: usize,
    shortcut: Shortcut,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Shortcut {
    Drop { drop_ref: String },
    Clipboard { image: ClipboardImage },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeSelection {
    project_id: String,
    conversation_id: String,
    limit: usize,
    request_id: Option<String>,
    shortcut_ref: Option<String>,
}

pub(crate) struct SelectionBinding<'a> {
    broker: &'a ConversationAttachmentIngress,
    reference: String,
}

impl Drop for SelectionBinding<'_> {
    fn drop(&mut self) {
        if let Ok(mut claims) = self.broker.claims.lock() {
            claims.remove(&self.reference);
        }
    }
}

fn object_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl ConversationAttachmentIngress {
    fn take_drop(
        &self,
        id: &str,
        scope: &ScopeKey,
        limit: usize,
    ) -> Result<Vec<PathBuf>, &'static str> {
        let mut slot = self.drop_offer.lock().map_err(|_| SELECTION_INVALID)?;
        if !slot.as_ref().is_some_and(|offer| {
            offer.id == id && &offer.scope == scope && offer.expires > Instant::now()
        }) {
            return Err(SELECTION_EXPIRED);
        }
        let paths = slot
            .take()
            .and_then(|offer| offer.paths)
            .ok_or(SELECTION_LIMIT)?;
        if paths.len() > limit {
            return Err(SELECTION_LIMIT);
        }
        if paths.is_empty() || !paths.iter().all(|path| path.is_absolute()) {
            return Err(SELECTION_INVALID);
        }
        Ok(paths)
    }

    pub(crate) fn bind<'a>(
        &'a self,
        scope: &AuthenticatedInterconnectScope,
        payload: &mut Value,
    ) -> Result<SelectionBinding<'a>, &'static str> {
        let request: ShortcutRequest =
            serde_json::from_value(std::mem::take(payload)).map_err(|_| SELECTION_INVALID)?;
        if !object_id(&request.project_id)
            || !object_id(&request.conversation_id)
            || !object_id(&request.request_id)
            || !(1..=MAX_SELECTION_FILES).contains(&request.limit)
        {
            return Err(SELECTION_INVALID);
        }
        let scope: ScopeKey = scope.into();
        let input = match request.shortcut {
            Shortcut::Drop { drop_ref } if object_id(&drop_ref) => {
                SelectionInput::Paths(self.take_drop(&drop_ref, &scope, request.limit)?)
            }
            Shortcut::Clipboard { image } => {
                image.validate_encoding(BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES)?;
                SelectionInput::Clipboard(image)
            }
            _ => return Err(SELECTION_INVALID),
        };
        let reference = ipc::random_hex(16)?;
        let mut claims = self.claims.lock().map_err(|_| SELECTION_INVALID)?;
        if claims.len() >= MAX_ACTIVE_SHORTCUTS {
            return Err(SELECTION_LIMIT);
        }
        *payload = json!({"project_id":request.project_id,"conversation_id":request.conversation_id,
            "request_id":request.request_id,"limit":request.limit,"shortcut_ref":reference});
        claims.insert(
            reference.clone(),
            SelectionClaim {
                scope,
                project_id: request.project_id,
                conversation_id: request.conversation_id,
                request_id: request.request_id,
                limit: request.limit,
                input,
            },
        );
        Ok(SelectionBinding {
            broker: self,
            reference,
        })
    }

    fn take_bound(
        &self,
        scope: ScopeKey,
        request: &NativeSelection,
    ) -> Result<SelectionInput, &'static str> {
        let reference = request
            .shortcut_ref
            .as_deref()
            .filter(|id| object_id(id))
            .ok_or(SELECTION_INVALID)?;
        let mut claims = self.claims.lock().map_err(|_| SELECTION_INVALID)?;
        if !claims.get(reference).is_some_and(|entry| {
            entry.scope == scope
                && entry.project_id == request.project_id
                && entry.conversation_id == request.conversation_id
                && Some(entry.request_id.as_str()) == request.request_id.as_deref()
                && entry.limit == request.limit
        }) {
            return Err(SELECTION_EXPIRED);
        }
        Ok(claims.remove(reference).ok_or(SELECTION_EXPIRED)?.input)
    }
}

pub(crate) fn uses_workbench_picker(payload: &Value) -> bool {
    payload.as_object().is_some_and(|fields| {
        !fields.contains_key("request_id") && !fields.contains_key("shortcut_ref")
    })
}

pub(crate) fn select_from_workbench(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    payload: Value,
) -> Result<Value, &'static str> {
    let use_picker = uses_workbench_picker(&payload);
    let request: NativeSelection =
        serde_json::from_value(payload).map_err(|_| SELECTION_INVALID)?;
    if !object_id(&request.project_id)
        || !object_id(&request.conversation_id)
        || !(1..=MAX_SELECTION_FILES).contains(&request.limit)
    {
        return Err(SELECTION_INVALID);
    }
    if use_picker {
        let files = app
            .dialog()
            .file()
            .set_title("选择对话附件")
            .blocking_pick_files()
            .unwrap_or_default();
        if files.len() > request.limit {
            return Err(SELECTION_LIMIT);
        }
        let paths = files
            .into_iter()
            .map(|file| file.into_path())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| SELECTION_INVALID)?;
        return Ok(json!({"paths": paths}));
    }
    let input = app
        .state::<ConversationAttachmentIngress>()
        .take_bound(scope.into(), &request)?;
    match input {
        SelectionInput::Paths(paths) => Ok(json!({"paths": paths})),
        SelectionInput::Clipboard(image) => {
            let identity = app.state::<DesktopIdentityState>();
            let store = app.state::<ConversationAttachmentStore>();
            let now = ipc::unix_time_ms()?;
            let (item, _) = stage_image(
                &identity,
                scope,
                &store,
                image,
                BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES,
                now,
            )?;
            let person = &scope.native.owner_person_id;
            let sources = store
                .materialize_for_sidecar(person, std::slice::from_ref(&item), now)
                .map_err(map_conversation_transfer_error)
                .and_then(|mut sources| sources.pop().ok_or(SELECTION_INVALID));
            match sources {
                Ok(source) => {
                    Ok(json!({"paths": [source.local_path], "clipboard_name": item.display_name}))
                }
                Err(error) => {
                    let _ = store.discard(person, &item.attachment_id, now);
                    Err(error)
                }
            }
        }
    }
}
