use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, DESKTOP_LAYOUT_CONTRACT_VERSION,
    DesktopLayoutDesktop, DesktopLayoutHostWindow, DesktopLayoutInstanceKind,
    DesktopLayoutInstanceProjectionRemoveRequest, DesktopLayoutLoadRequest,
    DesktopLayoutSaveRequest, DesktopLayoutSnapshot, DesktopLayoutStrategy, DesktopLayoutWindow,
    DesktopLayoutWindowKind, ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability,
    TraceContext,
};

use crate::ipc::{random_hex, unix_time_ms};

pub const DESKTOP_LAYOUT_LOAD_COMMAND: &str = "desktop.layout_load";
pub const DESKTOP_LAYOUT_SAVE_COMMAND: &str = "desktop.layout_save";
pub const DESKTOP_LAYOUT_REMOVE_INSTANCE_PROJECTION_COMMAND: &str =
    "desktop.layout_remove_instance_projection";
const LEGACY_DESKTOP_LAYOUT_CONTRACT_VERSION: u16 = 1;

#[derive(Deserialize)]
struct DesktopLayoutVersionProbe {
    contract_version: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDesktopLayoutSnapshot {
    contract_version: u16,
    desktop_id: String,
    revision: u64,
    saved_at_unix_ms: Option<u64>,
    windows: Vec<DesktopLayoutWindow>,
    active_window_id: Option<String>,
}

#[derive(Default)]
pub struct DesktopLayoutState {
    operation_lock: Mutex<()>,
}

impl DesktopLayoutState {
    pub fn handle_load(
        &self,
        request: CommandEnvelope<DesktopLayoutLoadRequest>,
        layout_directory: Option<&Path>,
    ) -> Result<CommandResponseEnvelope<DesktopLayoutSnapshot>, &'static str> {
        let trace = validate_request(&request, DESKTOP_LAYOUT_LOAD_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "desktop.layout_request_invalid")?;
        let Some(directory) = layout_directory else {
            return failed_response(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
                None,
            );
        };
        let _operation = self
            .operation_lock
            .lock()
            .map_err(|_| "desktop.layout_state_unavailable")?;
        let snapshot = load_snapshot(directory, &request.payload.desktop_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_save(
        &self,
        request: CommandEnvelope<DesktopLayoutSaveRequest>,
        layout_directory: Option<&Path>,
    ) -> Result<CommandResponseEnvelope<DesktopLayoutSnapshot>, &'static str> {
        let trace = validate_request(&request, DESKTOP_LAYOUT_SAVE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "desktop.layout_request_invalid")?;
        let Some(directory) = layout_directory else {
            return failed_response(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
                None,
            );
        };
        let _operation = self
            .operation_lock
            .lock()
            .map_err(|_| "desktop.layout_state_unavailable")?;
        let current = load_snapshot(directory, &request.payload.snapshot.desktop_id)?;
        if current.revision != request.payload.precondition.expected_revision {
            return failed_response(
                trace,
                request.command_id,
                "conflict.revision_mismatch",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
                Some(current.revision),
            );
        }
        let mut saved = request.payload.snapshot;
        saved.revision = current
            .revision
            .checked_add(1)
            .ok_or("desktop.layout_revision_exhausted")?;
        saved.saved_at_unix_ms = Some(unix_time_ms()?);
        saved
            .validate()
            .map_err(|_| "desktop.layout_snapshot_invalid")?;
        write_snapshot(directory, &saved)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, saved)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_remove_instance_projection(
        &self,
        request: CommandEnvelope<DesktopLayoutInstanceProjectionRemoveRequest>,
        layout_directory: Option<&Path>,
    ) -> Result<CommandResponseEnvelope<DesktopLayoutSnapshot>, &'static str> {
        let trace = validate_request(&request, DESKTOP_LAYOUT_REMOVE_INSTANCE_PROJECTION_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "desktop.layout_request_invalid")?;
        let Some(directory) = layout_directory else {
            return failed_response(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
                None,
            );
        };
        let _operation = self
            .operation_lock
            .lock()
            .map_err(|_| "desktop.layout_state_unavailable")?;
        let mut saved = load_snapshot(directory, &request.payload.desktop_id)?;
        let removed = remove_instance_projection(
            &mut saved,
            request.payload.instance_kind,
            &request.payload.target_id,
        );
        if !removed {
            return CommandResponseEnvelope::succeeded(trace, request.command_id, saved)
                .map_err(|_| "desktop.response_envelope_unavailable");
        }
        saved.revision = saved
            .revision
            .checked_add(1)
            .ok_or("desktop.layout_revision_exhausted")?;
        saved.saved_at_unix_ms = Some(unix_time_ms()?);
        saved
            .validate()
            .map_err(|_| "desktop.layout_snapshot_invalid")?;
        write_snapshot(directory, &saved)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, saved)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }
}

fn remove_instance_projection(
    snapshot: &mut DesktopLayoutSnapshot,
    instance_kind: DesktopLayoutInstanceKind,
    target_id: &str,
) -> bool {
    let window_kind = match instance_kind {
        DesktopLayoutInstanceKind::Browser => DesktopLayoutWindowKind::Browser,
        DesktopLayoutInstanceKind::ComponentView => DesktopLayoutWindowKind::ComponentView,
        DesktopLayoutInstanceKind::ServerForum => DesktopLayoutWindowKind::ServerForum,
    };
    let mut removed_any = false;
    for desktop in &mut snapshot.desktops {
        let removed_window_ids = desktop
            .windows
            .iter()
            .filter(|window| window.kind == window_kind && window.target_id == target_id)
            .map(|window| window.window_id.clone())
            .collect::<Vec<_>>();
        if removed_window_ids.is_empty() {
            continue;
        }
        removed_any = true;
        desktop
            .windows
            .retain(|window| window.kind != window_kind || window.target_id != target_id);
        if desktop
            .active_window_id
            .as_ref()
            .is_some_and(|active| removed_window_ids.contains(active))
        {
            desktop.active_window_id = desktop
                .windows
                .iter()
                .filter(|window| !window.hidden)
                .max_by_key(|window| window.z_order)
                .map(|window| window.window_id.clone());
        }
    }
    removed_any
}

fn load_snapshot(
    directory: &Path,
    desktop_id: &str,
) -> Result<DesktopLayoutSnapshot, &'static str> {
    let path = snapshot_path(directory, desktop_id)?;
    let recovery = snapshot_recovery_path(directory, desktop_id)?;
    let primary = read_snapshot_candidate(&path, desktop_id).ok();
    let recovered = read_snapshot_candidate(&recovery, desktop_id).ok();
    if let Some(snapshot) = [primary, recovered]
        .into_iter()
        .flatten()
        .max_by_key(|snapshot| snapshot.revision)
    {
        return Ok(snapshot);
    }
    if !path.exists() && !recovery.exists() {
        return DesktopLayoutSnapshot::empty(desktop_id.to_owned())
            .map_err(|_| "desktop.layout_snapshot_invalid");
    }
    Err("desktop.layout_snapshot_invalid")
}

fn read_snapshot_candidate(
    path: &Path,
    desktop_id: &str,
) -> Result<DesktopLayoutSnapshot, &'static str> {
    let bytes = fs::read(path).map_err(|_| "desktop.layout_read_failed")?;
    if bytes.len() > 1_048_576 {
        return Err("desktop.layout_snapshot_invalid");
    }
    let snapshot = deserialize_snapshot(&bytes)?;
    snapshot
        .validate()
        .map_err(|_| "desktop.layout_snapshot_invalid")?;
    if snapshot.desktop_id != desktop_id {
        return Err("desktop.layout_snapshot_invalid");
    }
    Ok(snapshot)
}

fn deserialize_snapshot(bytes: &[u8]) -> Result<DesktopLayoutSnapshot, &'static str> {
    let version: DesktopLayoutVersionProbe =
        serde_json::from_slice(bytes).map_err(|_| "desktop.layout_snapshot_invalid")?;
    match version.contract_version {
        DESKTOP_LAYOUT_CONTRACT_VERSION => {
            serde_json::from_slice(bytes).map_err(|_| "desktop.layout_snapshot_invalid")
        }
        LEGACY_DESKTOP_LAYOUT_CONTRACT_VERSION => {
            let legacy: LegacyDesktopLayoutSnapshot =
                serde_json::from_slice(bytes).map_err(|_| "desktop.layout_snapshot_invalid")?;
            migrate_legacy_snapshot(legacy)
        }
        _ => Err("desktop.layout_snapshot_invalid"),
    }
}

fn migrate_legacy_snapshot(
    legacy: LegacyDesktopLayoutSnapshot,
) -> Result<DesktopLayoutSnapshot, &'static str> {
    if legacy.contract_version != LEGACY_DESKTOP_LAYOUT_CONTRACT_VERSION {
        return Err("desktop.layout_snapshot_invalid");
    }
    let host_window = infer_legacy_host_window(&legacy.windows);
    let snapshot = DesktopLayoutSnapshot {
        contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
        desktop_id: legacy.desktop_id.clone(),
        revision: legacy.revision,
        saved_at_unix_ms: legacy.saved_at_unix_ms,
        active_desktop_id: legacy.desktop_id.clone(),
        desktops: vec![DesktopLayoutDesktop {
            desktop_id: legacy.desktop_id,
            name: "Desktop 1".to_owned(),
            layout_strategy: Some(DesktopLayoutStrategy::Overlap),
            windows: legacy.windows,
            active_window_id: legacy.active_window_id,
        }],
        host_window,
        ui_scale: 1.0,
    };
    snapshot
        .validate()
        .map_err(|_| "desktop.layout_snapshot_invalid")?;
    Ok(snapshot)
}

fn infer_legacy_host_window(windows: &[DesktopLayoutWindow]) -> DesktopLayoutHostWindow {
    let mut width = 960_i64;
    let mut height = 640_i64;
    for window in windows {
        width = width.max(i64::from(window.rect.x) + i64::from(window.rect.width));
        height = height.max(i64::from(window.rect.y) + i64::from(window.rect.height));
    }
    DesktopLayoutHostWindow {
        width: width.clamp(960, 16_384) as u32,
        height: height.clamp(640, 16_384) as u32,
    }
}

fn write_snapshot(directory: &Path, snapshot: &DesktopLayoutSnapshot) -> Result<(), &'static str> {
    fs::create_dir_all(directory).map_err(|_| "desktop.layout_write_failed")?;
    let target = snapshot_path(directory, &snapshot.desktop_id)?;
    let recovery = snapshot_recovery_path(directory, &snapshot.desktop_id)?;
    let temporary = directory.join(format!(".layout-{}.tmp", random_hex(12)?));
    let bytes = serde_json::to_vec_pretty(snapshot).map_err(|_| "desktop.layout_write_failed")?;
    write_synced_file(&temporary, &bytes)?;
    replace_snapshot_file(directory, &temporary, &target)?;
    let persisted = read_snapshot_candidate(&target, &snapshot.desktop_id)
        .map_err(|_| "desktop.layout_write_verification_failed")?;
    if &persisted != snapshot {
        return Err("desktop.layout_write_verification_failed");
    }

    let recovery_temporary = directory.join(format!(".layout-recovery-{}.tmp", random_hex(12)?));
    if write_synced_file(&recovery_temporary, &bytes).is_ok() {
        let _ = replace_snapshot_file(directory, &recovery_temporary, &recovery);
        let _ = fs::remove_file(&recovery_temporary);
    }
    Ok(())
}

fn write_synced_file(path: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    let mut file = fs::File::create(path).map_err(|_| "desktop.layout_write_failed")?;
    file.write_all(bytes)
        .map_err(|_| "desktop.layout_write_failed")?;
    file.sync_all().map_err(|_| "desktop.layout_write_failed")
}

fn replace_snapshot_file(
    directory: &Path,
    temporary: &Path,
    target: &Path,
) -> Result<(), &'static str> {
    if !target.exists() {
        return fs::rename(temporary, target).map_err(|_| "desktop.layout_write_failed");
    }
    let displaced = directory.join(format!(".layout-{}.bak", random_hex(12)?));
    fs::rename(target, &displaced).map_err(|_| "desktop.layout_write_failed")?;
    if fs::rename(temporary, target).is_err() {
        let _ = fs::rename(&displaced, target);
        return Err("desktop.layout_write_failed");
    }
    let _ = fs::remove_file(displaced);
    Ok(())
}

fn snapshot_path(directory: &Path, desktop_id: &str) -> Result<PathBuf, &'static str> {
    let request = DesktopLayoutLoadRequest {
        desktop_id: desktop_id.to_owned(),
    };
    request
        .validate()
        .map_err(|_| "desktop.layout_request_invalid")?;
    Ok(directory.join(format!("{}.layout.json", desktop_id.replace('.', "-"))))
}

fn snapshot_recovery_path(directory: &Path, desktop_id: &str) -> Result<PathBuf, &'static str> {
    let primary = snapshot_path(directory, desktop_id)?;
    Ok(primary.with_extension("layout.recovery.json"))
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
    current_revision: Option<u64>,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let mut error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    error.current_revision = current_revision;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        CommandOutcome, DESKTOP_LAYOUT_CONTRACT_VERSION, DesktopLayoutDesktop,
        DesktopLayoutHostWindow, DesktopLayoutRect, DesktopLayoutWindow, DesktopLayoutWindowKind,
        DesktopLayoutWindowPresentation,
    };

    use super::*;

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn local_file_manager_save_close_save_and_reload_preserves_ids_and_revisions() {
        let directory = fixture_directory();
        assert!(fs::read_dir(&directory).expect("owned fixture directory").next().is_none());
        let state = DesktopLayoutState::default();
        let mut draft = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).expect("new current layout");
        draft.desktops[0].windows = vec![file_manager_window("file-one", 1), file_manager_window("file-two", 2)];
        draft.desktops[0].windows[1].rect.x = 140;
        draft.desktops[0].active_window_id = Some("file-two".to_owned());
        let response = state.handle_save(file_layout_save_request(draft.clone(), "file-layout-save-first"), Some(&directory))
            .expect("save independent canonical file windows");
        let CommandOutcome::Succeeded { data: first } = response.outcome else {
            panic!("first multi-file save must succeed");
        };
        assert_eq!(first.revision, 1);
        assert!(first.saved_at_unix_ms.is_some());
        assert_eq!(first.desktops, draft.desktops);
        let mut closed_draft = first.clone();
        closed_draft.desktops[0].windows[0].presentation = Some(DesktopLayoutWindowPresentation::Closed);
        closed_draft.desktops[0].windows[0].hidden = true;
        closed_draft.desktops[0].windows[1].rect.width = 800;
        let mut third = file_manager_window("file-three", 3);
        third.presentation = Some(DesktopLayoutWindowPresentation::Minimized);
        closed_draft.desktops[0].windows.push(third);
        let response = state.handle_save(file_layout_save_request(closed_draft.clone(), "file-layout-save-closed"), Some(&directory))
            .expect("save after closing one independent file window");
        let CommandOutcome::Succeeded { data: second } = response.outcome else {
            panic!("closed file records must not poison the next layout save");
        };
        assert_eq!(second.revision, 2);
        assert_eq!(second.desktops, closed_draft.desktops);
        assert_eq!(second.desktops[0].windows.len(), 3);
        let load_request = CommandEnvelope::new(
            TraceContext::root("e".repeat(32), "f".repeat(16)).expect("trace"),
            "file-layout-load-cold", DESKTOP_LAYOUT_LOAD_COMMAND,
            DesktopLayoutLoadRequest { desktop_id: second.desktop_id.clone() },
        ).expect("load request");
        let response = DesktopLayoutState::default().handle_load(load_request, Some(&directory))
            .expect("reload through a fresh layout owner");
        let CommandOutcome::Succeeded { data: reopened } = response.outcome else {
            panic!("current saved multi-file layout must load");
        };
        assert_eq!(reopened, second);
        assert_eq!(reopened.desktops[0].windows[0].resolved_presentation(), DesktopLayoutWindowPresentation::Closed);
        assert_eq!(reopened.desktops[0].windows[2].resolved_presentation(), DesktopLayoutWindowPresentation::Minimized);
        let response = state.handle_save(file_layout_save_request(draft.clone(), "file-layout-save-stale"), Some(&directory))
            .expect("typed stale save response");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("the canonical multi-window exception must not bypass revision CAS");
        };
        assert_eq!(error.code, "conflict.revision_mismatch");
        assert_eq!(error.current_revision, Some(2));
        assert_eq!(load_snapshot(&directory, "desktop.personal").expect("stale save leaves disk unchanged"), second);
        let response = state.handle_save(file_layout_save_request(draft, "file-layout-save-no-owner"), None)
            .expect("typed missing-owner response");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("file layouts still require the authenticated owner directory");
        };
        assert_eq!(error.code, "identity.authentication_required");
        let recovery = read_snapshot_candidate(&snapshot_recovery_path(&directory, "desktop.personal").expect("recovery path"), "desktop.personal")
            .expect("verified recovery copy");
        assert_eq!(recovery, second);
        println!("LOCAL_FILE_MANAGER_LAYOUT_FIXTURE {}", directory.display());
    }

    #[test]
    fn snapshot_round_trip_is_revisioned_and_contains_no_render_payload() {
        let directory = fixture_directory();
        let snapshot = DesktopLayoutSnapshot {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id: "desktop.personal".to_owned(),
            revision: 1,
            saved_at_unix_ms: Some(1),
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![DesktopLayoutDesktop {
                desktop_id: "desktop.main".to_owned(),
                name: "Desktop 1".to_owned(),
                layout_strategy: Some(DesktopLayoutStrategy::Magnetic),
                windows: vec![workspace_window()],
                active_window_id: Some("window-01".to_owned()),
            }],
            host_window: DesktopLayoutHostWindow {
                width: 1280,
                height: 800,
            },
            ui_scale: 1.0,
        };
        write_snapshot(&directory, &snapshot).expect("write");
        let reopened = load_snapshot(&directory, "desktop.personal").expect("load");
        assert_eq!(reopened, snapshot);
        assert_eq!(
            reopened.desktops[0].layout_strategy,
            Some(DesktopLayoutStrategy::Magnetic)
        );
        let raw = fs::read_to_string(snapshot_path(&directory, "desktop.personal").expect("path"))
            .expect("raw");
        assert!(!raw.contains("render_target"));
        assert!(!raw.contains("body"));
        assert!(
            snapshot_recovery_path(&directory, "desktop.personal")
                .expect("recovery path")
                .exists()
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn missing_snapshot_loads_as_unsaved_empty_layout() {
        let directory = fixture_directory();
        let snapshot = load_snapshot(&directory, "desktop.personal").expect("empty");
        assert_eq!(snapshot.revision, 0);
        assert_eq!(snapshot.contract_version, DESKTOP_LAYOUT_CONTRACT_VERSION);
        assert_eq!(snapshot.active_desktop_id, "desktop.main");
        assert_eq!(snapshot.desktops.len(), 1);
        assert!(snapshot.desktops[0].windows.is_empty());
        assert!(snapshot.saved_at_unix_ms.is_none());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn corrupt_primary_recovers_the_last_verified_layout() {
        let directory = fixture_directory();
        let snapshot = DesktopLayoutSnapshot {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id: "desktop.personal".to_owned(),
            revision: 6,
            saved_at_unix_ms: Some(42),
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![DesktopLayoutDesktop {
                desktop_id: "desktop.main".to_owned(),
                name: "Desktop 1".to_owned(),
                layout_strategy: Some(DesktopLayoutStrategy::Overlap),
                windows: vec![workspace_window()],
                active_window_id: Some("window-01".to_owned()),
            }],
            host_window: DesktopLayoutHostWindow {
                width: 1440,
                height: 900,
            },
            ui_scale: 1.25,
        };
        write_snapshot(&directory, &snapshot).expect("write");
        fs::write(
            snapshot_path(&directory, "desktop.personal").expect("primary"),
            b"{not-json",
        )
        .expect("corrupt primary");

        let recovered = load_snapshot(&directory, "desktop.personal").expect("recover");
        assert_eq!(recovered, snapshot);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn removing_an_unknown_projection_does_not_advance_the_revision() {
        let directory = fixture_directory();
        let snapshot = DesktopLayoutSnapshot {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id: "desktop.personal".to_owned(),
            revision: 4,
            saved_at_unix_ms: Some(1),
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![DesktopLayoutDesktop {
                desktop_id: "desktop.main".to_owned(),
                name: "Desktop 1".to_owned(),
                layout_strategy: Some(DesktopLayoutStrategy::Overlap),
                windows: vec![browser_window("browser-window-01", 1)],
                active_window_id: Some("browser-window-01".to_owned()),
            }],
            host_window: DesktopLayoutHostWindow {
                width: 1280,
                height: 800,
            },
            ui_scale: 1.0,
        };
        write_snapshot(&directory, &snapshot).expect("write");
        let request = CommandEnvelope::new(
            TraceContext::root("c".repeat(32), "d".repeat(16)).expect("trace"),
            "layout-remove-missing",
            DESKTOP_LAYOUT_REMOVE_INSTANCE_PROJECTION_COMMAND,
            DesktopLayoutInstanceProjectionRemoveRequest {
                desktop_id: "desktop.personal".to_owned(),
                instance_kind: DesktopLayoutInstanceKind::Browser,
                target_id: "browser-0000000000000099".to_owned(),
            },
        )
        .expect("request");

        let response = DesktopLayoutState::default()
            .handle_remove_instance_projection(request, Some(&directory))
            .expect("remove missing projection");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("no-op projection removal must succeed");
        };
        assert_eq!(data.revision, 4);
        assert_eq!(
            load_snapshot(&directory, "desktop.personal").expect("load"),
            snapshot
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn instance_projection_removal_prunes_all_desktops_without_adopting_a_ui_draft() {
        let directory = fixture_directory();
        let mut first_browser = browser_window("browser-window-01", 2);
        first_browser.locked = true;
        let snapshot = DesktopLayoutSnapshot {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id: "desktop.personal".to_owned(),
            revision: 4,
            saved_at_unix_ms: Some(1),
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![
                DesktopLayoutDesktop {
                    desktop_id: "desktop.main".to_owned(),
                    name: "Desktop 1".to_owned(),
                    layout_strategy: Some(DesktopLayoutStrategy::Overlap),
                    windows: vec![workspace_window(), first_browser],
                    active_window_id: Some("browser-window-01".to_owned()),
                },
                DesktopLayoutDesktop {
                    desktop_id: "desktop.secondary".to_owned(),
                    name: "Desktop 2".to_owned(),
                    layout_strategy: Some(DesktopLayoutStrategy::Magnetic),
                    windows: vec![browser_window("browser-window-02", 1)],
                    active_window_id: Some("browser-window-02".to_owned()),
                },
            ],
            host_window: DesktopLayoutHostWindow {
                width: 1280,
                height: 800,
            },
            ui_scale: 1.0,
        };
        write_snapshot(&directory, &snapshot).expect("write");
        let request = CommandEnvelope::new(
            TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace"),
            "layout-remove-browser",
            DESKTOP_LAYOUT_REMOVE_INSTANCE_PROJECTION_COMMAND,
            DesktopLayoutInstanceProjectionRemoveRequest {
                desktop_id: "desktop.personal".to_owned(),
                instance_kind: DesktopLayoutInstanceKind::Browser,
                target_id: "browser-0000000000000001".to_owned(),
            },
        )
        .expect("request");

        let response = DesktopLayoutState::default()
            .handle_remove_instance_projection(request, Some(&directory))
            .expect("remove projection");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("projection removal must succeed");
        };
        assert_eq!(data.revision, 5);
        assert_eq!(data.desktops[0].windows.len(), 1);
        assert_eq!(
            data.desktops[0].active_window_id.as_deref(),
            Some("window-01")
        );
        assert!(data.desktops[1].windows.is_empty());
        assert!(data.desktops[1].active_window_id.is_none());
        let persisted = load_snapshot(&directory, "desktop.personal").expect("persisted");
        assert_eq!(persisted, data);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn forum_projection_removal_is_persisted_and_not_restored() {
        let directory = fixture_directory();
        let workspace_id = "a".repeat(32);
        let snapshot = DesktopLayoutSnapshot {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id: "desktop.workspace_forum".to_owned(),
            revision: 2,
            saved_at_unix_ms: Some(1),
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![DesktopLayoutDesktop {
                desktop_id: "desktop.main".to_owned(),
                name: "Desktop 1".to_owned(),
                layout_strategy: Some(DesktopLayoutStrategy::Overlap),
                windows: vec![workspace_window(), forum_window(&workspace_id)],
                active_window_id: Some("forum-window-01".to_owned()),
            }],
            host_window: DesktopLayoutHostWindow {
                width: 1280,
                height: 800,
            },
            ui_scale: 1.0,
        };
        write_snapshot(&directory, &snapshot).expect("write");
        let request = CommandEnvelope::new(
            TraceContext::root("e".repeat(32), "f".repeat(16)).expect("trace"),
            "layout-remove-forum",
            DESKTOP_LAYOUT_REMOVE_INSTANCE_PROJECTION_COMMAND,
            DesktopLayoutInstanceProjectionRemoveRequest {
                desktop_id: snapshot.desktop_id.clone(),
                instance_kind: DesktopLayoutInstanceKind::ServerForum,
                target_id: workspace_id,
            },
        )
        .expect("request");

        let response = DesktopLayoutState::default()
            .handle_remove_instance_projection(request, Some(&directory))
            .expect("remove forum projection");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("forum projection removal must succeed");
        };
        assert_eq!(data.revision, 3);
        assert!(
            data.desktops[0]
                .windows
                .iter()
                .all(|window| window.kind != DesktopLayoutWindowKind::ServerForum)
        );
        let reopened = load_snapshot(&directory, &snapshot.desktop_id).expect("reopen layout");
        assert_eq!(reopened, data);
        assert!(
            reopened.desktops[0]
                .windows
                .iter()
                .all(|window| window.kind != DesktopLayoutWindowKind::ServerForum)
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn version_one_snapshot_is_migrated_in_memory() {
        let directory = fixture_directory();
        let path = snapshot_path(&directory, "desktop.personal").expect("path");
        let legacy = serde_json::json!({
            "contract_version": 1,
            "desktop_id": "desktop.personal",
            "revision": 7,
            "saved_at_unix_ms": 42,
            "windows": [{
                "window_id": "window-01",
                "kind": "workspace_summary",
                "target_id": "workspace-01",
                "component_id": null,
                "view_id": null,
                "style_profile_ref": null,
                "browser_url": null,
                "rect": {"x": 10, "y": 20, "width": 640, "height": 480},
                "z_order": 1,
                "maximized": false
            }],
            "active_window_id": "window-01"
        });
        fs::write(
            &path,
            serde_json::to_vec_pretty(&legacy).expect("legacy json"),
        )
        .expect("write legacy");

        let migrated = load_snapshot(&directory, "desktop.personal").expect("migrate");
        assert_eq!(migrated.contract_version, DESKTOP_LAYOUT_CONTRACT_VERSION);
        assert_eq!(migrated.revision, 7);
        assert_eq!(migrated.active_desktop_id, "desktop.personal");
        assert_eq!(migrated.desktops.len(), 1);
        assert_eq!(migrated.desktops[0].desktop_id, "desktop.personal");
        assert_eq!(
            migrated.desktops[0].active_window_id.as_deref(),
            Some("window-01")
        );
        assert!(!migrated.desktops[0].windows[0].hidden);
        assert_eq!(migrated.host_window.width, 960);
        assert_eq!(migrated.host_window.height, 640);
        assert_eq!(migrated.ui_scale, 1.0);
        let _ = fs::remove_dir_all(directory);
    }

    fn workspace_window() -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            module_instance: None,
            window_id: "window-01".to_owned(),
            kind: DesktopLayoutWindowKind::WorkspaceSummary,
            target_id: "workspace-01".to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: None,
            browser_label: None,
            rect: DesktopLayoutRect {
                x: 10,
                y: 20,
                width: 640,
                height: 480,
            },
            z_order: 1,
            maximized: false,
            presentation: Some(DesktopLayoutWindowPresentation::Desktop),
            hidden: false,
            locked: true,
        }
    }

    fn file_manager_window(window_id: &str, z_order: u16) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            window_id: window_id.to_owned(), kind: DesktopLayoutWindowKind::FixedModule,
            target_id: "system.local_file_manager".to_owned(), z_order, locked: false,
            ..workspace_window()
        }
    }

    fn file_layout_save_request(snapshot: DesktopLayoutSnapshot, command_id: &str) -> CommandEnvelope<DesktopLayoutSaveRequest> {
        CommandEnvelope::new(
            TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace"),
            command_id, DESKTOP_LAYOUT_SAVE_COMMAND,
            DesktopLayoutSaveRequest {
                precondition: yichen_contracts::RevisionedWritePrecondition {
                    target_type: "desktop.layout".to_owned(), target_id: snapshot.desktop_id.clone(), expected_revision: snapshot.revision,
                },
                snapshot,
            },
        ).expect("same revision-bound save request as the production caller")
    }

    fn browser_window(window_id: &str, z_order: u16) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            module_instance: None,
            window_id: window_id.to_owned(),
            kind: DesktopLayoutWindowKind::Browser,
            target_id: "browser-0000000000000001".to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: Some("https://example.com/".to_owned()),
            browser_label: Some("Browser".to_owned()),
            rect: DesktopLayoutRect {
                x: 20,
                y: 30,
                width: 720,
                height: 480,
            },
            z_order,
            maximized: false,
            presentation: Some(DesktopLayoutWindowPresentation::Desktop),
            hidden: false,
            locked: true,
        }
    }

    fn forum_window(workspace_id: &str) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            module_instance: None,
            window_id: "forum-window-01".to_owned(),
            kind: DesktopLayoutWindowKind::ServerForum,
            target_id: workspace_id.to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: None,
            browser_label: None,
            rect: DesktopLayoutRect {
                x: 40,
                y: 40,
                width: 820,
                height: 580,
            },
            z_order: 2,
            maximized: false,
            presentation: Some(DesktopLayoutWindowPresentation::Desktop),
            hidden: false,
            locked: true,
        }
    }

    fn fixture_directory() -> PathBuf {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("yichen-layout-test-{}-{id}", std::process::id()));
        fs::create_dir_all(&directory).expect("fixture");
        directory
    }
}
