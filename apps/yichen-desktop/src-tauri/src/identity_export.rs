use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{Manager, Webview};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};

use crate::auth::{DesktopIdentityState, validate_identity_request};

const COMMAND: &str = "identity.export_credential";
const LOCAL_OWNER_REQUIRED: &str = "identity.export_local_owner_required";
const TARGET_INVALID: &str = "identity.export_target_invalid";
const TARGET_EXISTS: &str = "identity.package_target_exists";
const WRITE_FAILED: &str = "identity.export_write_failed";
static EXPORT_PICKER: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportCredentialRequest {}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportCredentialStatus {
    Saved,
    Cancelled,
}

#[tauri::command]
pub(crate) async fn identity_export_credential(
    caller: Webview,
    request: CommandEnvelope<ExportCredentialRequest>,
) -> Result<CommandResponseEnvelope<ExportCredentialStatus>, &'static str> {
    require_local_owner(&caller)?;
    validate_identity_request(&request, COMMAND)?;
    let app = caller.app_handle().clone();
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;

    tauri::async_runtime::spawn_blocking(move || {
        let _picker = EXPORT_PICKER.try_lock().map_err(|_| "identity.export_picker_busy")?;
        let identity = app.state::<DesktopIdentityState>();
        let require_current = || {
            require_local_owner(&caller)?;
            identity.check_interconnect_scope(&scope)
        };
        require_current()?;
        let parent = caller.window_ref().clone();
        let picked = app
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("导出身份凭证（另存为新文件）")
            .set_file_name("易辰身份凭证.yid")
            .add_filter("易辰正式身份包", &["yid"])
            .blocking_save_file();
        require_current()?;
        let status = if let Some(picked) = picked {
            let identities_root = scope
                .profile
                .paths()
                .identity_directory()
                .parent()
                .ok_or("identity.package_storage_unavailable")?;
            let target = new_export_path(
                picked.into_path().map_err(|_| TARGET_INVALID)?,
                identities_root,
            )?;
            let bytes = identity.read_formal_identity_export(&scope)?;
            require_current()?;
            let mut staged = tempfile::Builder::new()
                .prefix(".yichen-credential-export-")
                .tempfile_in(target.parent().ok_or(TARGET_INVALID)?)
                .map_err(|_| WRITE_FAILED)?;
            staged
                .write_all(&bytes)
                .and_then(|()| staged.as_file().sync_all())
                .map_err(|_| WRITE_FAILED)?;

            // Only the no-replace publication is fenced against logout or a session change.
            require_current()?;
            let commit = identity.enter_interconnect_commit(&scope)?;
            let published = staged.persist_noclobber(&target);
            drop(commit);
            published.map_err(|error| match error.error.kind() {
                ErrorKind::AlreadyExists => TARGET_EXISTS,
                _ => "identity.export_effect_uncertain",
            })?;
            ExportCredentialStatus::Saved
        } else {
            ExportCredentialStatus::Cancelled
        };
        CommandResponseEnvelope::succeeded(trace, request.command_id, status)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "identity.export_worker_unavailable")?
}

fn require_local_owner(caller: &Webview) -> Result<(), &'static str> {
    crate::standard_tasks::require_local_owner_webview(caller, LOCAL_OWNER_REQUIRED)
        .map_err(|_| LOCAL_OWNER_REQUIRED)
}

fn new_export_path(mut target: PathBuf, identities_root: &Path) -> Result<PathBuf, &'static str> {
    if !target.is_absolute() || target.file_name().is_none() {
        return Err(TARGET_INVALID);
    }
    if target.extension().is_none() {
        target.set_extension("yid");
    }
    if !target
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yid"))
    {
        return Err(TARGET_INVALID);
    }
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(TARGET_INVALID)?;
    yichen_file_native::validate_new_name(name).map_err(|_| TARGET_INVALID)?;
    let parent = target.parent().ok_or(TARGET_INVALID)?;
    #[cfg(windows)]
    require_local_volume(parent)?;
    let parent = parent.canonicalize().map_err(|_| TARGET_INVALID)?;
    #[cfg(windows)]
    require_local_volume(&parent)?;
    if !parent.is_dir() || parent.starts_with(identities_root) {
        return Err(TARGET_INVALID);
    }
    let target = parent.join(name);
    match target.symlink_metadata() {
        Ok(_) => Err(TARGET_EXISTS),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(target),
        Err(_) => Err(TARGET_INVALID),
    }
}

#[cfg(windows)]
fn require_local_volume(path: &Path) -> Result<(), &'static str> {
    use yichen_file_native::{LogicalDrive, resolve_logical_drive};

    // Do not turn the local identity commit fence into a network write.
    let drive = LogicalDrive::from_path(path).ok_or(TARGET_INVALID)?;
    let root = resolve_logical_drive(drive).map_err(|_| TARGET_INVALID)?;
    if root.network {
        return Err(TARGET_INVALID);
    }
    Ok(())
}
