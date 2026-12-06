use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, DESKTOP_LAYOUT_CONTRACT_VERSION,
    DesktopLayoutDesktop, DesktopLayoutHostWindow, DesktopLayoutInstanceKind,
    DesktopLayoutInstanceProjectionRemoveRequest, DesktopLayoutLoadRequest,
    DesktopLayoutSaveRequest, DesktopLayoutSnapshot, DesktopLayoutStrategy, DesktopLayoutWindow,
    DesktopLayoutWindowKind, DesktopLayoutWindowPresentation, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, Retryability, TraceContext,
};

use crate::ipc::{random_hex, unix_time_ms};

pub const DESKTOP_LAYOUT_LOAD_COMMAND: &str = "desktop.layout_load";
pub const DESKTOP_LAYOUT_SAVE_COMMAND: &str = "desktop.layout_save";
pub const DESKTOP_LAYOUT_REMOVE_INSTANCE_PROJECTION_COMMAND: &str =
    "desktop.layout_remove_instance_projection";
const LEGACY_DESKTOP_LAYOUT_CONTRACT_VERSION: u16 = 1;
const BROWSER_MODULE_STORAGE_EPOCH: u64 = 2;
const MAX_LAYOUT_SNAPSHOT_BYTES: u64 = 1048576;
const MAX_BROWSER_CUTOVER_BYTES: u64 = 4096;
const MAX_BROWSER_SNAPSHOT_DIGESTS: usize = 3;
const RETAINED_BROWSER_LAYOUT_DIRECTORY: &str = "browser-layout-retained-v1";

struct RetainedBrowserLayoutSource {
    archive_name: String,
    #[cfg(windows)]
    parent: yichen_file_native::NativeDirectory,
    #[cfg(windows)]
    archive: yichen_file_native::NativeDirectory,
    #[cfg(windows)]
    source: yichen_file_native::NativeFile,
    #[cfg(not(windows))]
    bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BrowserLayoutCutover {
    browser_module_epoch: u64,
    desktop_id: String,
    snapshot_digests: Vec<String>,
}

struct LayoutSnapshotCandidate {
    snapshot: DesktopLayoutSnapshot,
    digest: String,
}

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
                .filter(|window| {
                    window.resolved_presentation() == DesktopLayoutWindowPresentation::Desktop
                })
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
    let candidates = [primary, recovered];
    let cutover = if candidates
        .iter()
        .flatten()
        .any(|candidate| snapshot_contains_browser(&candidate.snapshot))
    {
        read_browser_cutover(directory, desktop_id).ok().flatten()
    } else {
        None
    };
    let authorized = |candidate: &LayoutSnapshotCandidate| {
        cutover
            .as_ref()
            .is_some_and(|record| record.snapshot_digests.contains(&candidate.digest))
    };
    if let Some(mut candidate) = candidates
        .into_iter()
        .flatten()
        .max_by_key(|candidate| (candidate.snapshot.revision, authorized(candidate)))
    {
        if !authorized(&candidate) {
            retire_legacy_browser_projections(&mut candidate.snapshot)?;
        }
        return Ok(candidate.snapshot);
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
) -> Result<LayoutSnapshotCandidate, &'static str> {
    let bytes = read_layout_snapshot_bytes(path)?.ok_or("desktop.layout_read_failed")?;
    let snapshot = deserialize_snapshot(&bytes)?;
    snapshot
        .validate()
        .map_err(|_| "desktop.layout_snapshot_invalid")?;
    if snapshot.desktop_id != desktop_id {
        return Err("desktop.layout_snapshot_invalid");
    }
    Ok(LayoutSnapshotCandidate {
        snapshot,
        digest: layout_snapshot_digest(&bytes),
    })
}

fn read_layout_snapshot_bytes(path: &Path) -> Result<Option<Vec<u8>>, &'static str> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("desktop.layout_read_failed"),
    };
    let mut bytes = Vec::new();
    file.take(MAX_LAYOUT_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "desktop.layout_read_failed")?;
    if bytes.len() as u64 > MAX_LAYOUT_SNAPSHOT_BYTES {
        return Err("desktop.layout_snapshot_invalid");
    }
    Ok(Some(bytes))
}

fn layout_snapshot_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn snapshot_contains_browser(snapshot: &DesktopLayoutSnapshot) -> bool {
    snapshot.desktops.iter().any(|desktop| {
        desktop
            .windows
            .iter()
            .any(|window| window.kind == DesktopLayoutWindowKind::Browser)
    })
}

fn browser_cutover_path(directory: &Path, desktop_id: &str) -> Result<PathBuf, &'static str> {
    Ok(snapshot_path(directory, desktop_id)?.with_extension("browser-v2.json"))
}

fn read_browser_cutover(
    directory: &Path,
    desktop_id: &str,
) -> Result<Option<BrowserLayoutCutover>, &'static str> {
    let path = browser_cutover_path(directory, desktop_id)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("desktop.browser_cutover_unavailable"),
    };
    let metadata = file
        .metadata()
        .map_err(|_| "desktop.browser_cutover_unavailable")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > MAX_BROWSER_CUTOVER_BYTES
    {
        return Err("desktop.browser_cutover_invalid");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("desktop.browser_cutover_invalid");
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_BROWSER_CUTOVER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "desktop.browser_cutover_unavailable")?;
    if bytes.len() as u64 > MAX_BROWSER_CUTOVER_BYTES {
        return Err("desktop.browser_cutover_invalid");
    }
    let record: BrowserLayoutCutover =
        serde_json::from_slice(&bytes).map_err(|_| "desktop.browser_cutover_invalid")?;
    if record.browser_module_epoch != BROWSER_MODULE_STORAGE_EPOCH
        || record.desktop_id != desktop_id
        || record.snapshot_digests.is_empty()
        || record.snapshot_digests.len() > MAX_BROWSER_SNAPSHOT_DIGESTS
        || record
            .snapshot_digests
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        || record.snapshot_digests.iter().any(|digest| {
            digest.len() != 64
                || !digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        })
    {
        return Err("desktop.browser_cutover_invalid");
    }
    Ok(Some(record))
}

fn publish_browser_snapshot_digest(
    directory: &Path,
    desktop_id: &str,
    digest: &str,
) -> Result<(), &'static str> {
    let previous = read_browser_cutover(directory, desktop_id)?;
    let mut digests = BTreeSet::from([digest.to_owned()]);
    if let Some(record) = &previous {
        for path in [
            snapshot_path(directory, desktop_id)?,
            snapshot_recovery_path(directory, desktop_id)?,
        ] {
            match read_layout_snapshot_bytes(&path) {
                Ok(Some(bytes)) => {
                    let persisted_digest = layout_snapshot_digest(&bytes);
                    if record.snapshot_digests.contains(&persisted_digest) {
                        digests.insert(persisted_digest);
                    }
                }
                Ok(None) | Err("desktop.layout_snapshot_invalid") => {}
                Err(_) => return Err("desktop.browser_cutover_unavailable"),
            }
        }
    }
    let record = BrowserLayoutCutover {
        browser_module_epoch: BROWSER_MODULE_STORAGE_EPOCH,
        desktop_id: desktop_id.to_owned(),
        snapshot_digests: digests.into_iter().collect(),
    };
    if previous.as_ref() == Some(&record) {
        return Ok(());
    }
    let marker = browser_cutover_path(directory, desktop_id)?;
    let temporary = directory.join(format!(".browser-cutover-{}.tmp", random_hex(12)?));
    let bytes = serde_json::to_vec(&record).map_err(|_| "desktop.browser_cutover_write_failed")?;
    write_synced_file(&temporary, &bytes).map_err(|_| "desktop.browser_cutover_write_failed")?;
    // Keep both still-persisted candidates authorized while preparing the new
    // one. A crash before or after the snapshot write cannot promote old bytes.
    #[cfg(windows)]
    let published = yichen_webview_native::durable_move(&temporary, &marker, true);
    #[cfg(not(windows))]
    let published = fs::rename(&temporary, &marker);
    if published.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err("desktop.browser_cutover_write_failed");
    }
    if read_browser_cutover(directory, desktop_id)?.as_ref() != Some(&record) {
        return Err("desktop.browser_cutover_write_failed");
    }
    Ok(())
}

fn retire_legacy_browser_projections(
    snapshot: &mut DesktopLayoutSnapshot,
) -> Result<(), &'static str> {
    let targets = snapshot
        .desktops
        .iter()
        .flat_map(|desktop| &desktop.windows)
        .filter(|window| window.kind == DesktopLayoutWindowKind::Browser)
        .map(|window| window.target_id.clone())
        .collect::<BTreeSet<_>>();
    if targets.is_empty() {
        return Ok(());
    }
    for target in targets {
        remove_instance_projection(snapshot, DesktopLayoutInstanceKind::Browser, &target);
    }
    snapshot
        .validate()
        .map_err(|_| "desktop.layout_snapshot_invalid")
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
            host_window: None,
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
    // Capture the old authorization before publishing a marker for this save.
    // Both persisted slots may contain different, otherwise unrecoverable data.
    let [primary_source, recovery_source] = prepare_browser_layout_sources(directory, &snapshot.desktop_id)?;
    let temporary = directory.join(format!(".layout-{}.tmp", random_hex(12)?));
    let bytes = serde_json::to_vec_pretty(snapshot).map_err(|_| "desktop.layout_write_failed")?;
    if bytes.len() as u64 > MAX_LAYOUT_SNAPSHOT_BYTES {
        return Err("desktop.layout_snapshot_invalid");
    }
    let digest = layout_snapshot_digest(&bytes);
    if snapshot_contains_browser(snapshot) {
        publish_browser_snapshot_digest(directory, &snapshot.desktop_id, &digest)?;
    }
    write_synced_file(&temporary, &bytes)?;
    replace_snapshot_with_retention(directory, &temporary, &target, primary_source)?;
    let persisted = read_snapshot_candidate(&target, &snapshot.desktop_id)
        .map_err(|_| "desktop.layout_write_verification_failed")?;
    if &persisted.snapshot != snapshot || persisted.digest != digest {
        return Err("desktop.layout_write_verification_failed");
    }

    let recovery_temporary = directory.join(format!(".layout-recovery-{}.tmp", random_hex(12)?));
    if write_synced_file(&recovery_temporary, &bytes).is_ok() {
        let _ = replace_snapshot_with_retention(directory, &recovery_temporary, &recovery, recovery_source);
        let _ = fs::remove_file(&recovery_temporary);
    }
    Ok(())
}

fn browser_layout_source_requires_retention(bytes: &[u8], desktop_id: &str,
    authorized: Option<&BrowserLayoutCutover>) -> bool {
    let Ok(snapshot) = deserialize_snapshot(bytes) else { return true; };
    if snapshot.desktop_id != desktop_id || snapshot.validate().is_err() { return true; }
    snapshot_contains_browser(&snapshot) && authorized.is_none_or(|record|
        !record.snapshot_digests.contains(&layout_snapshot_digest(bytes)))
}

fn prepare_browser_layout_sources(directory: &Path, desktop_id: &str)
    -> Result<[Option<RetainedBrowserLayoutSource>; 2], &'static str> {
    let failure = "desktop.browser_legacy_preservation_failed";
    let authorized = read_browser_cutover(directory, desktop_id).ok().flatten();
    let paths = [snapshot_path(directory, desktop_id)?, snapshot_recovery_path(directory, desktop_id)?];
    let mut result = [None, None];
    #[cfg(windows)]
    let parent = yichen_file_native::NativeDirectory::open_trusted(directory).map_err(|_| failure)?;
    for (index, path) in paths.iter().enumerate() {
        #[cfg(windows)]
        let (source, bytes) = {
            use yichen_file_native::NativeError;
            let mut file = match parent.open_file(path.file_name().ok_or(failure)?, true) {
                Ok(file) => file,
                Err(NativeError::NotFound) => continue,
                Err(_) => return Err(failure),
            };
            let before = file.snapshot().map_err(|_| failure)?;
            if before.length > MAX_LAYOUT_SNAPSHOT_BYTES { return Err(failure); }
            let bytes = file.read_range(before, 0, before.length as u32).map_err(|_| failure)?;
            (file, bytes)
        };
        #[cfg(not(windows))]
        let bytes = match read_layout_snapshot_bytes(path)? { Some(bytes) => bytes, None => continue };
        if !browser_layout_source_requires_retention(&bytes, desktop_id, authorized.as_ref()) { continue; }
        let role = if index == 0 { "primary" } else { "recovery" };
        let archive_name = format!("{}.{}.{}.{}.json", desktop_id.replace('.', "-"), role,
            layout_snapshot_digest(&bytes), random_hex(12)?);
        #[cfg(windows)]
        let archive = {
            use std::ffi::OsStr;
            use yichen_file_native::NativeError;
            match parent.open_directory(OsStr::new(RETAINED_BROWSER_LAYOUT_DIRECTORY)) {
                Ok(directory) => directory,
                Err(NativeError::NotFound) => parent.create_directory(RETAINED_BROWSER_LAYOUT_DIRECTORY).map_err(|_| failure)?,
                Err(_) => return Err(failure),
            }
        };
        result[index] = Some(RetainedBrowserLayoutSource { archive_name,
            #[cfg(windows)] parent: parent.clone(), #[cfg(windows)] archive, #[cfg(windows)] source,
            #[cfg(not(windows))] bytes });
    }
    Ok(result)
}

fn replace_snapshot_with_retention(directory: &Path, temporary: &Path, target: &Path,
    retained: Option<RetainedBrowserLayoutSource>) -> Result<(), &'static str> {
    let Some(retained) = retained else { return replace_snapshot_file(directory, temporary, target); };
    let failure = "desktop.browser_legacy_preservation_failed";
    #[cfg(windows)]
    {
        let new = retained.parent.open_file(temporary.file_name().ok_or(failure)?, true).map_err(|_| failure)?;
        let target_name = target.file_name().and_then(|name| name.to_str()).ok_or(failure)?;
        let parent = retained.parent.clone();
        publish_retained_browser_layout(retained, target_name, || new.rename_to(&parent, target_name).map(|_| ()))
    }
    #[cfg(not(windows))]
    {
        let archive = directory.join(RETAINED_BROWSER_LAYOUT_DIRECTORY);
        fs::create_dir_all(&archive).map_err(|_| failure)?;
        write_synced_file(&archive.join(retained.archive_name), &retained.bytes)?;
        if read_layout_snapshot_bytes(target)?.as_deref() != Some(retained.bytes.as_slice()) { return Err(failure); }
        replace_snapshot_file(directory, temporary, target)
    }
}

#[cfg(windows)]
fn publish_retained_browser_layout(retained: RetainedBrowserLayoutSource, target_name: &str,
    publish: impl FnOnce() -> Result<(), yichen_file_native::NativeError>) -> Result<(), &'static str> {
    // Move the same pinned entity, including its streams and metadata. The
    // create-only archive is data, never an input to layout restoration.
    retained.source.rename_to(&retained.archive, &retained.archive_name)
        .map_err(|_| "desktop.browser_legacy_preservation_failed")?;
    if publish().is_err() {
        // Never replace a competing target. A failed compensation leaves
        // the exact original in its archive rather than deleting either.
        let _ = retained.source.rename_to(&retained.parent, target_name);
        return Err("desktop.layout_write_failed");
    }
    Ok(())
}

fn write_synced_file(path: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "desktop.layout_write_failed")?;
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
    fn browser_proof_filters_only_old_projections_and_preserves_new_browser_saves() {
        let directory = fixture_directory();
        let mut old = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        old.revision = 8;
        let mut minimized = file_manager_window("minimized-file-manager", 3);
        minimized.presentation = Some(DesktopLayoutWindowPresentation::Minimized);
        old.desktops[0].windows = vec![
            workspace_window(),
            browser_window("old-browser", 2),
            minimized.clone(),
        ];
        old.desktops[0].active_window_id = Some("old-browser".into());
        let mut second = old.desktops[0].clone();
        second.desktop_id = "desktop.secondary".into();
        second.name = "Secondary".into();
        second.windows = vec![browser_window("old-browser-secondary", 1)];
        second.active_window_id = Some("old-browser-secondary".into());
        old.desktops.push(second);
        let path = snapshot_path(&directory, &old.desktop_id).unwrap();
        let recovery = snapshot_recovery_path(&directory, &old.desktop_id).unwrap();
        let old_bytes = serde_json::to_vec(&old).unwrap();
        fs::write(&path, &old_bytes).unwrap();

        let mut clean = load_snapshot(&directory, &old.desktop_id).unwrap();
        assert_eq!(clean.revision, 8);
        assert_eq!(
            clean.desktops[0].windows,
            vec![workspace_window(), minimized]
        );
        assert_eq!(
            clean.desktops[0].active_window_id.as_deref(),
            Some("window-01")
        );
        assert!(clean.desktops[1].windows.is_empty());
        assert_eq!(clean.desktops[1].active_window_id, None);
        assert_eq!(fs::read(&path).unwrap(), old_bytes);
        assert!(!recovery.exists());
        assert!(
            !browser_cutover_path(&directory, &old.desktop_id)
                .unwrap()
                .exists()
        );
        assert_eq!(load_snapshot(&directory, &old.desktop_id).unwrap(), clean);
        let mut new_window = browser_window("new-browser", 2);
        new_window.browser_url = Some("https://new.example/".to_owned());
        clean.desktops[0].windows.push(new_window);
        clean.revision += 1;
        write_snapshot(&directory, &clean).unwrap();
        for path in [&path, &recovery] {
            let raw = fs::read_to_string(path).unwrap();
            assert!(!raw.contains("https://example.com/"));
            assert!(!raw.contains("old-browser"));
            assert!(!raw.contains("browser_module_epoch"));
        }
        assert_eq!(load_snapshot(&directory, &old.desktop_id).unwrap(), clean);
        let retained = fs::read_dir(directory.join(RETAINED_BROWSER_LAYOUT_DIRECTORY)).unwrap()
            .map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
        assert_eq!(retained.len(), 1);
        assert_eq!(fs::read(&retained[0]).unwrap(), old_bytes);
        clean.revision += 1;
        write_snapshot(&directory, &clean).unwrap();
        assert_eq!(fs::read_dir(directory.join(RETAINED_BROWSER_LAYOUT_DIRECTORY)).unwrap().count(), 1,
            "recognized new browser saves must not keep producing old-layout archives");
        assert_eq!(fs::read(&retained[0]).unwrap(), old_bytes);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn browser_legacy_layout_ordinary_save_preserves_both_exact_source_slots_without_setup() {
        let directory = fixture_directory();
        let mut primary = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        primary.revision = 8;
        primary.desktops[0].windows = vec![workspace_window(), browser_window("old-primary", 2)];
        let mut recovery = primary.clone();
        recovery.revision = 7;
        recovery.desktops[0].windows[1].browser_url = Some("https://recovery.example/private-page".into());
        let originals = [serde_json::to_vec(&primary).unwrap(), serde_json::to_vec_pretty(&recovery).unwrap()];
        fs::write(snapshot_path(&directory, &primary.desktop_id).unwrap(), &originals[0]).unwrap();
        fs::write(snapshot_recovery_path(&directory, &primary.desktop_id).unwrap(), &originals[1]).unwrap();
        let clean = load_snapshot(&directory, &primary.desktop_id).unwrap();
        assert!(!snapshot_contains_browser(&clean));
        let state = DesktopLayoutState::default();
        let response = state.handle_save(layout_save_request(clean, "retained-browser-layout-save"), Some(&directory)).unwrap();
        assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
        let archives = fs::read_dir(directory.join(RETAINED_BROWSER_LAYOUT_DIRECTORY)).unwrap()
            .map(|entry| fs::read(entry.unwrap().path()).unwrap()).collect::<Vec<_>>();
        assert_eq!(archives.len(), 2);
        for original in &originals { assert!(archives.contains(original), "retain exact bytes, not reserialized projections"); }
        assert!(!snapshot_contains_browser(&load_snapshot(&directory, &primary.desktop_id).unwrap()));
        assert!(!browser_cutover_path(&directory, &primary.desktop_id).unwrap().exists(), "the archive never grants browser activation");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn browser_legacy_layout_archive_failure_preserves_originals_and_does_not_publish_proof() {
        let directory = fixture_directory();
        let mut legacy = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        legacy.desktops[0].windows.push(browser_window("old-browser", 1));
        let original = serde_json::to_vec(&legacy).unwrap();
        let primary = snapshot_path(&directory, &legacy.desktop_id).unwrap();
        let recovery = snapshot_recovery_path(&directory, &legacy.desktop_id).unwrap();
        fs::write(&primary, &original).unwrap();
        fs::write(&recovery, &original).unwrap();
        let archive = directory.join(RETAINED_BROWSER_LAYOUT_DIRECTORY);
        fs::write(&archive, b"unknown existing owner file").unwrap();
        let mut replacement = legacy.clone();
        replacement.revision += 1;
        replacement.desktops[0].windows[0].browser_url = Some("https://new.example/".into());
        assert!(write_snapshot(&directory, &replacement).is_err());
        for path in [&primary, &recovery] { assert_eq!(fs::read(path).unwrap(), original); }
        assert_eq!(fs::read(archive).unwrap(), b"unknown existing owner file");
        assert!(!browser_cutover_path(&directory, &legacy.desktop_id).unwrap().exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn browser_legacy_layout_publication_failure_never_replaces_a_competing_target() {
        for competing in [false, true] {
            let directory = fixture_directory();
            let mut legacy = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
            legacy.desktops[0].windows.push(browser_window("old-browser", 1));
            let original = serde_json::to_vec(&legacy).unwrap();
            let primary = snapshot_path(&directory, &legacy.desktop_id).unwrap();
            fs::write(&primary, &original).unwrap();
            let [source, _] = prepare_browser_layout_sources(&directory, &legacy.desktop_id).unwrap();
            let source = source.unwrap();
            let archive = directory.join(RETAINED_BROWSER_LAYOUT_DIRECTORY).join(&source.archive_name);
            let target_name = primary.file_name().unwrap().to_str().unwrap();
            assert_eq!(publish_retained_browser_layout(source, target_name, || {
                if competing { fs::write(&primary, b"competing owner data").unwrap(); }
                Err(yichen_file_native::NativeError::Unavailable)
            }), Err("desktop.layout_write_failed"));
            if competing {
                assert_eq!(fs::read(&primary).unwrap(), b"competing owner data");
                assert_eq!(fs::read(&archive).unwrap(), original);
            } else {
                assert_eq!(fs::read(&primary).unwrap(), original);
                assert!(!archive.exists());
            }
            assert!(!browser_cutover_path(&directory, &legacy.desktop_id).unwrap().exists());
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn unmarked_recovery_cannot_resurrect_old_browser_addresses() {
        let directory = fixture_directory();
        let mut old = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        old.desktops[0]
            .windows
            .push(browser_window("old-browser", 1));
        fs::write(
            snapshot_path(&directory, &old.desktop_id).unwrap(),
            b"invalid",
        )
        .unwrap();
        fs::write(
            snapshot_recovery_path(&directory, &old.desktop_id).unwrap(),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let clean = load_snapshot(&directory, &old.desktop_id).unwrap();
        assert!(clean.desktops[0].windows.is_empty());
        assert_eq!(clean.revision, old.revision);
        assert_eq!(load_snapshot(&directory, &old.desktop_id).unwrap(), clean);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn unreadable_or_unknown_browser_proof_cannot_block_nonbrowser_layout() {
        let directory = fixture_directory();
        let mut legacy = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        legacy.desktops[0].windows = vec![workspace_window(), browser_window("old-browser", 2)];
        let path = snapshot_path(&directory, &legacy.desktop_id).unwrap();
        let marker = browser_cutover_path(&directory, &legacy.desktop_id).unwrap();
        let old = serde_json::to_vec(&legacy).unwrap();
        let future = serde_json::to_vec(&serde_json::json!({
            "browser_module_epoch": 3,
            "desktop_id": legacy.desktop_id,
            "snapshot_digests": [layout_snapshot_digest(&old)],
        }))
        .unwrap();
        for bad in [b"malformed".as_slice(), &future] {
            fs::write(&path, &old).unwrap();
            fs::write(&marker, bad).unwrap();
            let mut clean = load_snapshot(&directory, &legacy.desktop_id).unwrap();
            assert_eq!(clean.desktops[0].windows, vec![workspace_window()]);
            assert_eq!(fs::read(&path).unwrap(), old);
            assert!(write_snapshot(&directory, &legacy).is_err());
            assert_eq!(fs::read(&path).unwrap(), old);
            clean.revision += 1;
            write_snapshot(&directory, &clean).expect("nonbrowser save must not depend on proof");
            assert_eq!(fs::read(&marker).unwrap(), bad);
            assert_eq!(
                load_snapshot(&directory, &legacy.desktop_id).unwrap(),
                clean
            );
        }
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        let clean = load_snapshot(&directory, &legacy.desktop_id).unwrap();
        assert_eq!(clean.desktops[0].windows, vec![workspace_window()]);
        assert!(write_snapshot(&directory, &legacy).is_err());
        assert!(marker.is_dir());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn browser_proof_distinguishes_rollback_bytes_even_at_same_or_higher_revision() {
        let directory = fixture_directory();
        let mut old = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        old.revision = 9;
        old.desktops[0].windows = vec![workspace_window(), browser_window("old-browser", 2)];
        let mut current = old.clone();
        let mut new_window = browser_window("new-browser", 2);
        new_window.browser_url = Some("https://new.example/".to_owned());
        current.desktops[0].windows[1] = new_window;
        write_snapshot(&directory, &current).unwrap();

        let recovery = snapshot_recovery_path(&directory, &old.desktop_id).unwrap();
        fs::write(&recovery, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(load_snapshot(&directory, &old.desktop_id).unwrap(), current);

        // The rollback program never rewrites the sidecar and can advance
        // revision past it. Preserve its newer nonbrowser window changes.
        old.revision += 1;
        old.desktops[0].windows[0].rect.x += 80;
        fs::write(&recovery, serde_json::to_vec(&old).unwrap()).unwrap();
        let reopened = load_snapshot(&directory, &old.desktop_id).unwrap();
        assert_eq!(reopened.revision, old.revision);
        assert_eq!(
            reopened.desktops[0].windows,
            vec![old.desktops[0].windows[0].clone()]
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn browser_proof_is_published_before_first_snapshot_and_keeps_both_recovery_candidates() {
        let directory = fixture_directory();
        let mut first = DesktopLayoutSnapshot::empty("desktop.personal".to_owned()).unwrap();
        let path = snapshot_path(&directory, &first.desktop_id).unwrap();
        let recovery = snapshot_recovery_path(&directory, &first.desktop_id).unwrap();
        first.revision = 1;
        first.desktops[0]
            .windows
            .push(browser_window("first-browser", 1));
        let first_bytes = serde_json::to_vec_pretty(&first).unwrap();
        let first_digest = layout_snapshot_digest(&first_bytes);
        publish_browser_snapshot_digest(&directory, &first.desktop_id, &first_digest).unwrap();
        // If the process stops before publishing the layout, the proof alone
        // cannot create a window; after publication even the first save is v2.
        let unsaved = load_snapshot(&directory, &first.desktop_id).unwrap();
        assert!(unsaved.desktops[0].windows.is_empty());
        assert_eq!(unsaved.revision, 0);
        fs::write(&path, &first_bytes).unwrap();
        assert_eq!(load_snapshot(&directory, &first.desktop_id).unwrap(), first);
        fs::write(&recovery, &first_bytes).unwrap();

        let mut next = first.clone();
        next.revision += 1;
        next.desktops[0].windows[0].browser_url = Some("https://new.example/".to_owned());
        let next_bytes = serde_json::to_vec_pretty(&next).unwrap();
        let next_digest = layout_snapshot_digest(&next_bytes);
        publish_browser_snapshot_digest(&directory, &first.desktop_id, &next_digest).unwrap();
        assert_eq!(load_snapshot(&directory, &first.desktop_id).unwrap(), first);
        // The recovery write can fail; the two slots then refer to different
        // authorized digests and both must remain usable during the next save.
        fs::write(&path, &next_bytes).unwrap();
        assert_eq!(load_snapshot(&directory, &first.desktop_id).unwrap(), next);
        let pending_digest = "a".repeat(64);
        publish_browser_snapshot_digest(&directory, &first.desktop_id, &pending_digest).unwrap();
        let marker = read_browser_cutover(&directory, &first.desktop_id)
            .unwrap()
            .unwrap();
        assert_eq!(marker.snapshot_digests.len(), MAX_BROWSER_SNAPSHOT_DIGESTS);
        for digest in [first_digest, next_digest, pending_digest] {
            assert!(marker.snapshot_digests.contains(&digest));
        }
        fs::write(&path, b"interrupted primary").unwrap();
        assert_eq!(load_snapshot(&directory, &first.desktop_id).unwrap(), first);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn local_file_manager_save_close_save_and_reload_preserves_ids_and_revisions() {
        let directory = fixture_directory();
        assert!(
            fs::read_dir(&directory)
                .expect("owned fixture directory")
                .next()
                .is_none()
        );
        let state = DesktopLayoutState::default();
        let mut draft = DesktopLayoutSnapshot::empty("desktop.personal".to_owned())
            .expect("new current layout");
        draft.desktops[0].windows = vec![
            file_manager_window("file-one", 1),
            file_manager_window("file-two", 2),
        ];
        draft.desktops[0].windows[1].rect.x = 140;
        draft.desktops[0].active_window_id = Some("file-two".to_owned());
        let response = state
            .handle_save(
                layout_save_request(draft.clone(), "file-layout-save-first"),
                Some(&directory),
            )
            .expect("save independent canonical file windows");
        let CommandOutcome::Succeeded { data: first } = response.outcome else {
            panic!("first multi-file save must succeed");
        };
        assert_eq!(first.revision, 1);
        assert!(first.saved_at_unix_ms.is_some());
        assert_eq!(first.desktops, draft.desktops);
        let mut closed_draft = first.clone();
        closed_draft.desktops[0].windows[0].presentation =
            Some(DesktopLayoutWindowPresentation::Closed);
        closed_draft.desktops[0].windows[0].hidden = true;
        closed_draft.desktops[0].windows[1].rect.width = 800;
        let mut third = file_manager_window("file-three", 3);
        third.presentation = Some(DesktopLayoutWindowPresentation::Minimized);
        closed_draft.desktops[0].windows.push(third);
        let response = state
            .handle_save(
                layout_save_request(closed_draft.clone(), "file-layout-save-closed"),
                Some(&directory),
            )
            .expect("save after closing one independent file window");
        let CommandOutcome::Succeeded { data: second } = response.outcome else {
            panic!("closed file records must not poison the next layout save");
        };
        assert_eq!(second.revision, 2);
        assert_eq!(second.desktops, closed_draft.desktops);
        assert_eq!(second.desktops[0].windows.len(), 3);
        let load_request = CommandEnvelope::new(
            TraceContext::root("e".repeat(32), "f".repeat(16)).expect("trace"),
            "file-layout-load-cold",
            DESKTOP_LAYOUT_LOAD_COMMAND,
            DesktopLayoutLoadRequest {
                desktop_id: second.desktop_id.clone(),
            },
        )
        .expect("load request");
        let response = DesktopLayoutState::default()
            .handle_load(load_request, Some(&directory))
            .expect("reload through a fresh layout owner");
        let CommandOutcome::Succeeded { data: reopened } = response.outcome else {
            panic!("current saved multi-file layout must load");
        };
        assert_eq!(reopened, second);
        assert_eq!(
            reopened.desktops[0].windows[0].resolved_presentation(),
            DesktopLayoutWindowPresentation::Closed
        );
        assert_eq!(
            reopened.desktops[0].windows[2].resolved_presentation(),
            DesktopLayoutWindowPresentation::Minimized
        );
        let response = state
            .handle_save(
                layout_save_request(draft.clone(), "file-layout-save-stale"),
                Some(&directory),
            )
            .expect("typed stale save response");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("the canonical multi-window exception must not bypass revision CAS");
        };
        assert_eq!(error.code, "conflict.revision_mismatch");
        assert_eq!(error.current_revision, Some(2));
        assert_eq!(
            load_snapshot(&directory, "desktop.personal")
                .expect("stale save leaves disk unchanged"),
            second
        );
        let response = state
            .handle_save(
                layout_save_request(draft, "file-layout-save-no-owner"),
                None,
            )
            .expect("typed missing-owner response");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("file layouts still require the authenticated owner directory");
        };
        assert_eq!(error.code, "identity.authentication_required");
        let recovery = read_snapshot_candidate(
            &snapshot_recovery_path(&directory, "desktop.personal").expect("recovery path"),
            "desktop.personal",
        )
        .expect("verified recovery copy");
        assert_eq!(recovery.snapshot, second);
        println!("LOCAL_FILE_MANAGER_LAYOUT_FIXTURE {}", directory.display());
    }

    #[test]
    fn version_two_layout_saves_independent_desktop_sizes_after_loading_legacy_data() {
        let directory = fixture_directory();
        let desktop_id = "desktop.personal";
        let path = snapshot_path(&directory, desktop_id).expect("layout path");
        let legacy = serde_json::json!({
            "contract_version": 2,
            "desktop_id": desktop_id,
            "revision": 6,
            "saved_at_unix_ms": 42,
            "active_desktop_id": "desktop.main",
            "desktops": [
                { "desktop_id": "desktop.main", "name": "Main", "windows": [workspace_window()], "active_window_id": "window-01" },
                { "desktop_id": "desktop.secondary", "name": "Secondary", "windows": [], "active_window_id": null }
            ],
            "host_window": { "width": 1280, "height": 800 },
            "ui_scale": 1.25
        });
        fs::write(&path, serde_json::to_vec(&legacy).expect("legacy v2 JSON")).expect("legacy file");

        let before = load_snapshot(&directory, desktop_id).expect("read old v2 layout");
        assert_eq!(before.revision, 6);
        assert!(
            before
                .desktops
                .iter()
                .all(|desktop| desktop.host_window.is_none())
        );
        let mut draft = before.clone();
        let secondary_size = DesktopLayoutHostWindow {
            width: 1720,
            height: 940,
        };
        draft.desktops[0].host_window = Some(before.host_window.clone());
        draft.desktops[1].host_window = Some(secondary_size.clone());
        draft.active_desktop_id = "desktop.secondary".to_owned();
        draft.host_window = secondary_size;
        let state = DesktopLayoutState::default();
        let response = state
            .handle_save(
                layout_save_request(draft.clone(), "geometry-layout-save"),
                Some(&directory),
            )
            .expect("save updated v2 layout");
        let CommandOutcome::Succeeded { data: saved } = response.outcome else {
            panic!("desktop size save must succeed");
        };
        assert_eq!(saved.revision, 7);
        assert_eq!(saved.desktops, draft.desktops);

        let stale = state
            .handle_save(
                layout_save_request(before, "geometry-layout-stale-save"),
                Some(&directory),
            )
            .expect("typed stale save response");
        let CommandOutcome::Failed { error } = stale.outcome else {
            panic!("a stale writer must not overwrite desktop sizes");
        };
        assert_eq!(error.code, "conflict.revision_mismatch");
        assert_eq!(error.current_revision, Some(7));
        assert_eq!(
            load_snapshot(&directory, desktop_id).expect("cold read"),
            saved
        );
        fs::write(&path, b"invalid primary").expect("simulate interrupted primary");
        assert_eq!(
            load_snapshot(&directory, desktop_id).expect("recovery read"),
            saved
        );
        fs::remove_file(path).expect("clean primary fixture");
        fs::remove_file(snapshot_recovery_path(&directory, desktop_id).expect("recovery path"))
            .expect("clean recovery fixture");
        fs::remove_dir(directory).expect("clean fixture directory");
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
                host_window: None,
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
                host_window: None,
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
                host_window: None,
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
                    host_window: None,
                    windows: vec![workspace_window(), first_browser],
                    active_window_id: Some("browser-window-01".to_owned()),
                },
                DesktopLayoutDesktop {
                    desktop_id: "desktop.secondary".to_owned(),
                    name: "Desktop 2".to_owned(),
                    layout_strategy: Some(DesktopLayoutStrategy::Magnetic),
                    host_window: None,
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
                host_window: None,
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
        assert_eq!(migrated.desktops[0].host_window, None);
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
            window_id: window_id.to_owned(),
            kind: DesktopLayoutWindowKind::FixedModule,
            target_id: "system.local_file_manager".to_owned(),
            z_order,
            locked: false,
            ..workspace_window()
        }
    }

    fn layout_save_request(
        snapshot: DesktopLayoutSnapshot,
        command_id: &str,
    ) -> CommandEnvelope<DesktopLayoutSaveRequest> {
        CommandEnvelope::new(
            TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace"),
            command_id,
            DESKTOP_LAYOUT_SAVE_COMMAND,
            DesktopLayoutSaveRequest {
                precondition: yichen_contracts::RevisionedWritePrecondition {
                    target_type: "desktop.layout".to_owned(),
                    target_id: snapshot.desktop_id.clone(),
                    expected_revision: snapshot.revision,
                },
                snapshot,
            },
        )
        .expect("same revision-bound save request as the production caller")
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
