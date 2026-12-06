//! GPT-SoVITS file selection is native-only; the renderer gets opaque references.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Mutex;
use tauri::{AppHandle, Manager, Webview};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};

use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::{ipc, ipc_caller};

const COMMAND: &str = "beichen.settings.sovits_import";
pub(crate) const SELECT_OPERATION: &str = "settings.sovits_import.select";
pub(crate) const START_OPERATION: &str = "settings.sovits_import.start";
const INVALID: &str = "model.import_request_invalid";
static PICKER: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SovitsImportRequest {
    Pick {
        slot: SovitsImportSlot,
    },
    Start {
        channel_id: String,
        selections: SovitsImportSelections,
        reference: Option<SovitsImportReference>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SovitsImportSlot {
    Gpt,
    Sovits,
    Reference,
}

impl SovitsImportSlot {
    fn picker(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Gpt => ("gpt", "选择 GPT 权重", "ckpt"),
            Self::Sovits => ("sovits", "选择 SoVITS 权重", "pth"),
            Self::Reference => ("reference", "选择 PCM WAV 参考音频", "wav"),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SovitsImportSelections {
    gpt: String,
    sovits: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SovitsImportReference {
    text: String,
    language: String,
}

fn valid_selection(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

impl SovitsImportRequest {
    fn validate(&self) -> Result<(), &'static str> {
        let Self::Start { channel_id, selections, reference } = self else { return Ok(()) };
        if channel_id.is_empty() || channel_id.chars().count() > 128 || channel_id.chars().any(|c| c < ' ')
            || !valid_selection(&selections.gpt) || !valid_selection(&selections.sovits)
            || selections.reference.as_deref().is_some_and(|selection| !valid_selection(selection))
            || selections.reference.is_some() != reference.is_some()
        {
            return Err(INVALID);
        }
        if reference.as_ref().is_some_and(|item| item.text.trim().is_empty()
            || item.text.chars().count() > 2000 || !matches!(item.language.as_str(), "zh" | "en"))
        {
            return Err("model.reference_text_required");
        }
        Ok(())
    }
}

#[tauri::command]
pub(crate) async fn beichen_settings_sovits_import(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<SovitsImportRequest>,
) -> Result<CommandResponseEnvelope<Value>, String> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != COMMAND { return Err(INVALID.to_owned()); }
    if !ipc_caller::is_main_renderer(&caller) { return Err("model.local_desktop_required".to_owned()); }
    if !cfg!(windows) { return Err("model.import_platform_unsupported".to_owned()); }
    request.payload.validate()?;
    let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let worker = app.state::<DesktopBeichenState>().sovits_import_worker_scope(&scope.native.owner_person_id)?;

    tauri::async_runtime::spawn_blocking(move || -> Result<CommandResponseEnvelope<Value>, String> {
        let identity = app.state::<DesktopIdentityState>();
        let require_current = || identity.check_interconnect_scope(&scope)
            .map_err(|_| "beichen.request_owner_mismatch");
        require_current()?;
        let pending = match request.payload {
            SovitsImportRequest::Pick { slot } => {
                let _picker = PICKER.try_lock().map_err(|_| "beichen.settings.sovits_picker_busy")?;
                let (slot, title, extension) = slot.picker();
                let parent = caller.window_ref().clone();
                let selected = app.dialog().file().set_parent(&parent)
                    .set_title(title).add_filter(title, &[extension]).blocking_pick_file();
                require_current()?;
                selected.map(|selected| {
                    let path = selected.into_path().map_err(|_| "model.import_source_invalid")?;
                    let path = path.to_str().filter(|path| path.len() <= 32_768)
                        .ok_or("model.import_source_invalid")?;
                    Ok::<_, &'static str>((SELECT_OPERATION, json!({"scope": scope.epoch, "slot": slot, "path": path})))
                }).transpose()?
            }
            SovitsImportRequest::Start { channel_id, selections, reference } => Some((
                START_OPERATION,
                json!({"scope": scope.epoch, "channel_id": channel_id, "selections": selections, "reference": reference}),
            )),
        };
        let result = if let Some((operation, payload)) = pending {
            app.state::<DesktopBeichenState>()
                .sovits_import_operation(&scope.native.owner_person_id, worker, operation, payload, &trace)
                .map_err(|error| error.code)?
        } else {
            Value::Null
        };
        require_current()?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable".to_owned())
    }).await.map_err(|_| "beichen.settings.sovits_import_failed")?
}
