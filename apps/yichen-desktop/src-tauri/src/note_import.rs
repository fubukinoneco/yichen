//! Path-free owner UI for the shared offline note converter.
use std::{
    ffi::OsString,
    fs,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, Webview};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
mod original_photo;
mod receipt;
mod source_snapshot;

use source_snapshot::Source;

use crate::{
    auth::{AuthenticatedInterconnectScope, DesktopIdentityState},
    beichen::DesktopBeichenState,
    ipc, standard_tasks, vision_utility,
};

const INVALID: &str = "notebook.import_invalid";
const IO: &str = "notebook.import_io_failed";
const EXPIRED: &str = "notebook.import_selection_expired";
const LIMITS: &str = "notebook.import_limits_exceeded";
const TARGET_EXISTS: &str = "notebook.import_target_exists";
type Reply = Result<CommandResponseEnvelope<Value>, &'static str>;

pub(crate) struct ImportState {
    busy: Mutex<()>,
    selected: Mutex<Option<Selection>>,
    reads: tokio::sync::Semaphore,
}

impl Default for ImportState {
    fn default() -> Self {
        Self {
            busy: Mutex::default(),
            selected: Mutex::default(),
            reads: tokio::sync::Semaphore::new(2),
        }
    }
}

struct Selection {
    id: String,
    epoch: String,
    owner: String,
    expires: Instant,
    sources: Vec<Source>,
    images: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cancel {
    selection_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Photo {
    selection_id: String,
    index: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Save {
    selection_id: String,
    options: Value,
    order: Option<Vec<usize>>,
}

fn current(view: &Webview, scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
    standard_tasks::require_local_owner_webview(view, "notebook.import_owner_required")?;
    view.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)
}

async fn command<T: Send + 'static>(
    view: Webview,
    request: CommandEnvelope<T>,
    name: &'static str,
    action: impl FnOnce(
        &Webview,
        &AuthenticatedInterconnectScope,
        &ImportState,
        T,
    ) -> Result<Value, &'static str>
    + Send
    + 'static,
) -> Reply {
    request.validate().map_err(|_| INVALID)?;
    if request.command != name {
        return Err(INVALID);
    }
    standard_tasks::require_local_owner_webview(&view, "notebook.import_owner_required")?;
    let scope = view
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = view.state::<ImportState>();
        let _lock = state.busy.try_lock().map_err(|_| "notebook.import_busy")?;
        current(&view, &scope)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| INVALID)?;
        let result = action(&view, &scope, &state, request.payload)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result).map_err(|_| INVALID)
    })
    .await
    .map_err(|_| IO)?
}

fn utility_stage(view: &Webview) -> Result<tempfile::TempDir, &'static str> {
    let (_, _, root) = view.state::<DesktopBeichenState>().vision_utility_roots();
    tempfile::Builder::new()
        .prefix("note-import-")
        .tempdir_in(root)
        .map_err(|_| IO)
}

fn utility(
    view: &Webview,
    scope: &AuthenticatedInterconnectScope,
    stage: &Path,
    request: Value,
) -> Result<Value, &'static str> {
    let (executable, _, root) = view.state::<DesktopBeichenState>().vision_utility_roots();
    current(view, scope)?;
    let manifest = stage.join("request.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&request).map_err(|_| INVALID)?,
    )
    .map_err(|_| IO)?;
    let result = vision_utility::run_bounded_process(
        executable,
        &root,
        "note-import",
        [
            OsString::from("--note-conversion"),
            manifest.into_os_string(),
        ],
        Duration::from_secs(180),
        131072,
        Some(&|| current(view, scope).is_ok()),
    )
    .map_err(|error| match error {
        vision_utility::VisionUtilityError::TimedOut => "notebook.import_timed_out",
        vision_utility::VisionUtilityError::Cancelled => "notebook.import_scope_changed",
        _ => "notebook.import_worker_unavailable",
    })?;
    current(view, scope)?;
    if !result.status.success() {
        return Err(match result.status.code() {
            Some(3) => "notebook.import_worker_unavailable",
            Some(4) => "notebook.import_invalid_option",
            Some(5) => LIMITS,
            _ => "notebook.import_conversion_failed",
        });
    }
    serde_json::from_slice(&result.stdout).map_err(|_| "notebook.import_worker_invalid")
}

#[tauri::command]
pub(crate) async fn notebook_import_pick(
    caller: Webview,
    request: CommandEnvelope<Empty>,
) -> Reply {
    command(
        caller,
        request,
        "notebook.import_pick",
        |view, scope, state, _| {
            let Some(picks) = view
                .dialog()
                .file()
                .set_title("选择笔记文件或多张笔记照片")
                .blocking_pick_files()
            else {
                return Ok(json!({"cancelled":true}));
            };
            if !(1..=source_snapshot::MAX_SOURCES).contains(&picks.len()) {
                return Err(LIMITS);
            }
            let files = picks
                .into_iter()
                .map(|file| file.into_path().map_err(|_| INVALID))
                .collect::<Result<Vec<_>, _>>()?;
            let names = files
                .iter()
                .map(|p| p.file_name().and_then(|s| s.to_str()).ok_or(INVALID))
                .collect::<Result<Vec<_>, _>>()?;
            current(view, scope)?;
            let stage = utility_stage(view)?;
            let (sources, inputs) =
                source_snapshot::stage_selection(stage.path(), &files, || current(view, scope))?;
            let inspection = utility(
                view,
                scope,
                stage.path(),
                json!({"action":"inspect","inputs":inputs}),
            )?;
            let inspection = with_display_names(inspection, &names)?;
            for source in &sources {
                source.verify_binding()?;
            }
            current(view, scope)?;
            let id = ipc::random_hex(24)?;
            let result =
                json!({"cancelled":false,"selection_id":id,"names":names,"inspection":inspection});
            *state.selected.lock().map_err(|_| IO)? = Some(Selection {
                id,
                sources,
                images: inspection["kind"] == "image" && inspection["supported"] == true,
                owner: scope.native.owner_person_id.clone(),
                epoch: scope.epoch.clone(),
                expires: Instant::now() + Duration::from_secs(1800),
            });
            Ok(result)
        },
    )
    .await
}

fn with_display_names(mut inspection: Value, names: &[&str]) -> Result<Value, &'static str> {
    let sources = inspection
        .get_mut("inputs")
        .and_then(Value::as_array_mut)
        .filter(|items| items.len() == names.len())
        .ok_or("notebook.import_worker_invalid")?;
    for (source, name) in sources.iter_mut().zip(names) {
        source
            .as_object_mut()
            .ok_or("notebook.import_worker_invalid")?
            .insert("name".into(), json!(name));
    }
    Ok(inspection)
}

fn matches(s: &Selection, id: &str, scope: &AuthenticatedInterconnectScope) -> bool {
    s.id == id
        && s.epoch == scope.epoch
        && s.owner == scope.native.owner_person_id
        && s.expires > Instant::now()
}

// A visible row may read just its selected original. No thumbnail cache,
// transcode, EXIF transformation or Base64 copy crosses this boundary.
#[tauri::command]
pub(crate) async fn notebook_import_photo(
    caller: Webview,
    request: CommandEnvelope<Photo>,
) -> Result<tauri::ipc::Response, &'static str> {
    request.validate().map_err(|_| INVALID)?;
    if request.command != "notebook.import_photo" {
        return Err(INVALID);
    }
    standard_tasks::require_local_owner_webview(&caller, "notebook.import_owner_required")?;
    let scope = caller
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = caller.state::<ImportState>();
        let _permit = state
            .reads
            .try_acquire()
            .map_err(|_| "notebook.import_busy")?;
        current(&caller, &scope)?;
        let selected_source = || {
            let lock = state.selected.lock().map_err(|_| IO)?;
            let selected = lock
                .as_ref()
                .filter(|s| s.images && matches(s, &request.payload.selection_id, &scope))
                .ok_or(EXPIRED)?;
            selected
                .sources
                .get(request.payload.index)
                .cloned()
                .ok_or(INVALID)
        };
        let bytes = selected_source()?.photo()?;
        current(&caller, &scope)?;
        selected_source()?;
        Ok(tauri::ipc::Response::new(bytes))
    })
    .await
    .map_err(|_| IO)?
}

fn ordered<T: Clone>(files: &[T], order: Option<&[usize]>) -> Result<Vec<T>, &'static str> {
    let Some(order) = order else {
        return Ok(files.to_vec());
    };
    let mut sorted = order.to_vec();
    sorted.sort_unstable();
    if sorted.into_iter().ne(0..files.len()) {
        return Err(INVALID);
    }
    Ok(order.iter().map(|&idx| files[idx].clone()).collect())
}

#[tauri::command]
pub(crate) async fn notebook_import_save(caller: Webview, request: CommandEnvelope<Save>) -> Reply {
    command(
        caller,
        request,
        "notebook.import_save",
        |view, scope, state, req| {
            if !req.options.is_object() || req.options.to_string().len() > 8192 {
                return Err(INVALID);
            }
            let sources = {
                let selected = state.selected.lock().map_err(|_| IO)?;
                let selected = selected
                    .as_ref()
                    .filter(|s| matches(s, &req.selection_id, scope))
                    .ok_or(EXPIRED)?;
                ordered(&selected.sources, req.order.as_deref())?
            };
            let Some(picked) = view
                .dialog()
                .file()
                .set_title("另存为新的笔记文档")
                .set_file_name("笔记.docx")
                .add_filter("Word 文档", &["docx"])
                .blocking_save_file()
            else {
                return Ok(json!({"cancelled":true}));
            };
            current(view, scope)?;
            let target = picked.into_path().map_err(|_| INVALID)?;
            if !target
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("docx"))
            {
                return Err(INVALID);
            }
            if target.try_exists().map_err(|_| IO)? {
                return Err(TARGET_EXISTS);
            }
            let stage = utility_stage(view)?;
            let inputs =
                source_snapshot::stage_verified(stage.path(), &sources, || current(view, scope))?;
            let output_stage = tempfile::Builder::new()
                .prefix(".note-import-")
                .tempdir_in(target.parent().ok_or(INVALID)?)
                .map_err(|_| IO)?;
            let output = output_stage.path().join("book.docx");
            let receipt = utility(
                view,
                scope,
                stage.path(),
                json!({"action":"convert","inputs":inputs,"output":output,"options":req.options}),
            )?;
            if receipt["format"] != "docx"
                || receipt["page_count"].as_u64().unwrap_or(0) == 0
                || !output
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
            {
                return Err("notebook.import_worker_invalid");
            }
            for source in &sources {
                source.verify_binding()?;
            }
            let output = tempfile::TempPath::try_from_path(output).map_err(|_| IO)?;
            let identity = view.state::<DesktopIdentityState>();
            current(view, scope)?;
            let _commit = identity.enter_interconnect_commit(scope)?;
            persist_new(output, &target)?;
            *state.selected.lock().map_err(|_| IO)? = None;
            Ok(receipt::saved(&target, &receipt))
        },
    )
    .await
}

fn persist_new(output: tempfile::TempPath, target: &Path) -> Result<(), &'static str> {
    output.persist_noclobber(target).map_err(|err| {
        if err.error.kind() == std::io::ErrorKind::AlreadyExists {
            TARGET_EXISTS
        } else {
            IO
        }
    })
}

#[tauri::command]
pub(crate) async fn notebook_import_cancel(
    caller: Webview,
    request: CommandEnvelope<Cancel>,
) -> Reply {
    command(
        caller,
        request,
        "notebook.import_cancel",
        |_, scope, state, req| {
            let mut selected = state.selected.lock().map_err(|_| IO)?;
            if selected
                .as_ref()
                .is_some_and(|s| matches(s, &req.selection_id, scope))
            {
                *selected = None;
            }
            Ok(json!({}))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn order_must_be_an_exact_permutation() {
        assert_eq!(ordered(&["a", "b"], Some(&[1, 0])).unwrap(), ["b", "a"]);
        for order in [&[0, 0][..], &[0], &[0, 2]] {
            assert_eq!(ordered(&["a", "b"], Some(order)), Err(INVALID));
        }
    }
    #[test]
    fn renderer_cannot_supply_host_paths() {
        assert!(serde_json::from_value::<Empty>(json!({"inputs":["x"]})).is_err());
        assert!(
            serde_json::from_value::<Save>(json!({"selection_id":"a","options":{},"output":"x"}))
                .is_err()
        );
    }

    #[test]
    fn original_names_replace_private_snapshot_names() {
        let inspection = json!({"inputs":[{"name":"input-0000.bin","size_bytes":13}]});
        let result = with_display_names(inspection, &["\u{539f}\u{4ef6}.sdocx"]).unwrap();
        assert_eq!(result["inputs"][0]["name"], "\u{539f}\u{4ef6}.sdocx");
        assert_eq!(result["inputs"][0]["size_bytes"], 13);
        assert!(with_display_names(json!(17), &["photo.jpg"]).is_err());
        assert!(with_display_names(json!({"inputs":[]}), &["photo.jpg"]).is_err());
    }

    #[test]
    fn late_collision_cannot_overwrite_destination() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("book.docx");
        fs::write(&output, b"complete staged document").unwrap();
        let target = root.path().join("chosen.docx");
        fs::write(&target, b"late creation of existing document").unwrap();
        let output = tempfile::TempPath::try_from_path(output).unwrap();
        assert_eq!(persist_new(output, &target), Err(TARGET_EXISTS));
        assert_eq!(
            fs::read(&target).unwrap(),
            b"late creation of existing document"
        );
    }
}
