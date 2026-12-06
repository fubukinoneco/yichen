use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

use serde::{Deserialize, Serialize};
use tauri::{Manager, State, Webview};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, YICHEN_DIAGNOSTIC_APPEND_COMMAND,
    YICHEN_DIAGNOSTIC_CONTRACT_VERSION, YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS,
    YICHEN_DIAGNOSTIC_MAX_RECORD_BYTES, YICHEN_DIAGNOSTIC_RECENT_COMMAND,
    YichenDiagnosticAppendRequest, YichenDiagnosticCode, YichenDiagnosticRecentRequest,
    YichenDiagnosticRecentResult, YichenDiagnosticRecord, YichenDiagnosticResult,
    YichenDiagnosticSubsystem,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::beichen_recovery::BeichenRecoveryCoordinator;
use crate::ipc::{random_hex, unix_time_ms};

mod support_export;
pub(crate) mod support_log;
use support_log::{DesktopSupportLog, LogDirectoryError, checked_log_directory};

const ACTIVE_FILE_NAME: &str = "diagnostics-v1.jsonl";
const ROTATED_FILE_NAME: &str = "diagnostics-v1.1.jsonl";
const ROTATED_BACKUP_FILE_NAME: &str = ".diagnostics-v1.1.backup.jsonl";
const MAX_SEGMENT_RECORDS: usize = 256;
const MAX_SEGMENT_BYTES: u64 = 64 * 1024;
const DIAGNOSTICS_PATH_UNSAFE: &str = "yichen.diagnostics_path_unsafe";
const DIAGNOSTICS_WRITE_FAILED: &str = "yichen.diagnostics_write_failed";
const OPEN_SUPPORT_LOGS_COMMAND: &str = "yichen.support_logs_open";
const SUPPORT_LOG_OWNER_SURFACE_REQUIRED: &str = "yichen.support_log_owner_surface_required";
const BEICHEN_SUPPORT_DIRECTORY: &str = "runtime_state/beichen_hub/xingshi_graph/system_events/support";

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[derive(Clone)]
pub struct DesktopDiagnosticsState {
    store: Arc<Mutex<DiagnosticsStore>>,
    support_log: DesktopSupportLog,
    workbench_support_log: DesktopSupportLog,
}

struct DiagnosticsStore {
    logs_directory: PathBuf,
    directory: PathBuf,
    active_records: usize,
    active_bytes: u64,
    active_healthy: bool,
    next_sequence: u64,
    #[cfg(test)]
    fail_next: Option<DiagnosticsFailpoint>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiagnosticsFailpoint {
    AfterWrite,
    RotationCommit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiagnosticWriteDurability {
    Flush,
    SyncData,
}

impl DesktopDiagnosticsState {
    #[must_use]
    pub fn new(logs_directory: &Path) -> Self {
        let directory = logs_directory.join("yichen");
        let storage_ready = ensure_storage_directory(logs_directory, &directory).is_ok();
        if storage_ready {
            let _ = recover_rotation(&directory);
        }
        let active = if storage_ready {
            inspect_segment(&directory, &directory.join(ACTIVE_FILE_NAME))
        } else {
            SegmentInspection::default()
        };
        let rotated = if storage_ready {
            inspect_segment(&directory, &directory.join(ROTATED_FILE_NAME))
        } else {
            SegmentInspection::default()
        };
        let next_sequence = active
            .max_sequence
            .max(rotated.max_sequence)
            .saturating_add(1)
            .max(1);
        // Keep the checked ancestor alive through best-effort Workbench preparation.
        if let Ok(_logs_guard) = checked_log_directory(logs_directory) {
            let _ = ensure_storage_directory(
                logs_directory,
                &logs_directory.join("llm_workbench"),
            );
        }
        Self {
            store: Arc::new(Mutex::new(DiagnosticsStore {
                logs_directory: logs_directory.to_path_buf(),
                directory,
                active_records: active.records,
                active_bytes: active.bytes,
                active_healthy: active.healthy,
                next_sequence,
                #[cfg(test)]
                fail_next: None,
            })),
            support_log: DesktopSupportLog::new(logs_directory),
            workbench_support_log: DesktopSupportLog::new_workbench(logs_directory),
        }
    }

    pub(crate) fn support_log(&self) -> &DesktopSupportLog {
        &self.support_log
    }

    pub(crate) fn workbench_support_log(&self) -> &DesktopSupportLog {
        &self.workbench_support_log
    }

    pub fn record(
        &self,
        code: YichenDiagnosticCode,
        component_id: Option<&str>,
    ) -> Result<YichenDiagnosticRecord, &'static str> {
        self.record_with_context(code, component_id, None, None, None)
    }

    pub fn record_with_context(
        &self,
        code: YichenDiagnosticCode,
        component_id: Option<&str>,
        instance_id: Option<&str>,
        trace_id: Option<&str>,
        cause_code: Option<&str>,
    ) -> Result<YichenDiagnosticRecord, &'static str> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| "yichen.diagnostics_unavailable")?;
        let record = store.append(
            code,
            component_id.map(str::to_owned),
            instance_id.map(str::to_owned),
            trace_id.map(str::to_ascii_lowercase),
            cause_code.map(str::to_owned),
            None,
        )?;
        drop(store);
        self.support_log.record_component(&record);
        Ok(record)
    }

    fn append_request(
        &self,
        request: YichenDiagnosticAppendRequest,
    ) -> Result<YichenDiagnosticRecord, &'static str> {
        request
            .validate()
            .map_err(|_| "yichen.diagnostics_request_invalid")?;
        let mut store = self
            .store
            .lock()
            .map_err(|_| "yichen.diagnostics_unavailable")?;
        let record = store.append(
            request.code,
            request.component_id,
            request.instance_id,
            request.trace_id.map(|value| value.to_ascii_lowercase()),
            request.cause_code,
            Some(request.correlation_id.to_ascii_lowercase()),
        )?;
        drop(store);
        self.support_log.record_component(&record);
        Ok(record)
    }

    fn recent(&self, limit: u16) -> Result<Vec<YichenDiagnosticRecord>, &'static str> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| "yichen.diagnostics_unavailable")?;
        store.recent(limit.clamp(1, YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS) as usize)
    }

    #[cfg(test)]
    fn fail_next(&self, failpoint: DiagnosticsFailpoint) {
        self.store.lock().expect("diagnostics test lock").fail_next = Some(failpoint);
    }
}

impl DiagnosticsStore {
    fn append(
        &mut self,
        code: YichenDiagnosticCode,
        component_id: Option<String>,
        instance_id: Option<String>,
        trace_id: Option<String>,
        cause_code: Option<String>,
        correlation_id: Option<String>,
    ) -> Result<YichenDiagnosticRecord, &'static str> {
        ensure_storage_directory(&self.logs_directory, &self.directory)?;
        recover_rotation(&self.directory)?;
        self.refresh_active_health()?;
        let disposition = code.disposition();
        let record = YichenDiagnosticRecord {
            contract_version: YICHEN_DIAGNOSTIC_CONTRACT_VERSION,
            sequence: self.next_sequence,
            recorded_at_unix_ms: unix_time_ms()
                .map_err(|_| "yichen.diagnostics_clock_unavailable")?,
            code,
            severity: disposition.severity,
            subsystem: YichenDiagnosticSubsystem::ComponentRuntime,
            operation: disposition.operation,
            phase: disposition.phase,
            result: disposition.result,
            retryable: disposition.retryable,
            correlation_id: correlation_id
                .unwrap_or_else(|| format!("{:032x}", self.next_sequence)),
            trace_id,
            component_id,
            instance_id,
            cause_code,
        };
        record
            .validate()
            .map_err(|_| "yichen.diagnostics_record_invalid")?;
        let mut encoded =
            serde_json::to_vec(&record).map_err(|_| "yichen.diagnostics_record_invalid")?;
        encoded.push(b'\n');
        if encoded.len() > YICHEN_DIAGNOSTIC_MAX_RECORD_BYTES {
            return Err("yichen.diagnostics_record_invalid");
        }
        let encoded_len =
            u64::try_from(encoded.len()).map_err(|_| "yichen.diagnostics_record_invalid")?;
        if self.active_records >= MAX_SEGMENT_RECORDS
            || self.active_bytes.saturating_add(encoded_len) > MAX_SEGMENT_BYTES
        {
            self.rotate()?;
        }

        let active = self.directory.join(ACTIVE_FILE_NAME);
        let mut file = open_segment_for_append(&self.directory, &active)?;
        let original_len = file.metadata().map_err(|_| DIAGNOSTICS_WRITE_FAILED)?.len();
        if original_len != self.active_bytes {
            self.reinspect_active()?;
            return Err(DIAGNOSTICS_WRITE_FAILED);
        }
        let mut write_result = file
            .write_all(&encoded)
            .map_err(|_| DIAGNOSTICS_WRITE_FAILED);
        #[cfg(test)]
        if write_result.is_ok() && self.take_failpoint(DiagnosticsFailpoint::AfterWrite) {
            write_result = Err(DIAGNOSTICS_WRITE_FAILED);
        }
        if write_result.is_ok() {
            write_result = match write_durability(record.result) {
                DiagnosticWriteDurability::Flush => {
                    file.flush().map_err(|_| DIAGNOSTICS_WRITE_FAILED)
                }
                DiagnosticWriteDurability::SyncData => {
                    file.sync_data().map_err(|_| DIAGNOSTICS_WRITE_FAILED)
                }
            };
        }
        if let Err(error) = write_result {
            drop(file);
            let rollback_succeeded =
                rollback_segment_to_len(&self.directory, &active, original_len).is_ok();
            if rollback_succeeded {
                self.reinspect_active()?;
            } else {
                self.active_healthy = false;
            }
            return Err(error);
        }
        self.active_records = self.active_records.saturating_add(1);
        self.active_bytes = self.active_bytes.saturating_add(encoded_len);
        self.active_healthy = true;
        self.next_sequence = self.next_sequence.saturating_add(1);
        Ok(record)
    }

    fn refresh_active_health(&mut self) -> Result<(), &'static str> {
        let active = self.directory.join(ACTIVE_FILE_NAME);
        let observed_bytes = safe_segment_len(&self.directory, &active)?;
        let expected_bytes =
            (self.active_records > 0 || self.active_bytes > 0).then_some(self.active_bytes);
        if !self.active_healthy || observed_bytes != expected_bytes {
            let inspected = inspect_segment(&self.directory, &active);
            if inspected.healthy {
                self.active_records = inspected.records;
                self.active_bytes = inspected.bytes;
                self.active_healthy = true;
            } else {
                safe_remove_segment(&self.directory, &active)?;
                self.active_records = 0;
                self.active_bytes = 0;
                self.active_healthy = true;
            }
        }
        Ok(())
    }

    fn rotate(&mut self) -> Result<(), &'static str> {
        let active = self.directory.join(ACTIVE_FILE_NAME);
        let rotated = self.directory.join(ROTATED_FILE_NAME);
        let backup = self.directory.join(ROTATED_BACKUP_FILE_NAME);
        recover_rotation(&self.directory)?;
        let active_exists = safe_segment_len(&self.directory, &active)?.is_some();
        if !active_exists {
            self.active_records = 0;
            self.active_bytes = 0;
            self.active_healthy = true;
            return Ok(());
        }
        let rotated_exists = safe_segment_len(&self.directory, &rotated)?.is_some();
        if rotated_exists {
            safe_rename_segment(&self.directory, &rotated, &backup)?;
        }
        #[cfg(test)]
        let fail_commit = self.take_failpoint(DiagnosticsFailpoint::RotationCommit);
        #[cfg(not(test))]
        let fail_commit = false;
        let commit = if fail_commit {
            Err(DIAGNOSTICS_WRITE_FAILED)
        } else {
            safe_rename_segment(&self.directory, &active, &rotated)
        };
        if let Err(error) = commit {
            if rotated_exists {
                let _ = safe_rename_segment(&self.directory, &backup, &rotated);
            }
            return Err(error);
        }
        let _ = safe_remove_segment(&self.directory, &backup);
        self.active_records = 0;
        self.active_bytes = 0;
        self.active_healthy = true;
        Ok(())
    }

    fn recent(&mut self, limit: usize) -> Result<Vec<YichenDiagnosticRecord>, &'static str> {
        ensure_storage_directory(&self.logs_directory, &self.directory)?;
        recover_rotation(&self.directory)?;
        let mut records = read_segment(&self.directory, &self.directory.join(ROTATED_FILE_NAME))?;
        records.extend(read_segment(
            &self.directory,
            &self.directory.join(ACTIVE_FILE_NAME),
        )?);
        records.sort_unstable_by_key(|record| record.sequence);
        let keep_from = records.len().saturating_sub(limit);
        records.drain(0..keep_from);
        records.reverse();
        Ok(records)
    }

    fn reinspect_active(&mut self) -> Result<(), &'static str> {
        let active = self.directory.join(ACTIVE_FILE_NAME);
        let inspected = inspect_segment(&self.directory, &active);
        if !inspected.healthy {
            self.active_healthy = false;
            return Err(DIAGNOSTICS_WRITE_FAILED);
        }
        self.active_records = inspected.records;
        self.active_bytes = inspected.bytes;
        self.active_healthy = true;
        Ok(())
    }

    #[cfg(test)]
    fn take_failpoint(&mut self, failpoint: DiagnosticsFailpoint) -> bool {
        if self.fail_next == Some(failpoint) {
            self.fail_next = None;
            true
        } else {
            false
        }
    }
}

fn write_durability(result: YichenDiagnosticResult) -> DiagnosticWriteDurability {
    if result == YichenDiagnosticResult::Succeeded {
        DiagnosticWriteDurability::Flush
    } else {
        DiagnosticWriteDurability::SyncData
    }
}

struct SegmentInspection {
    records: usize,
    bytes: u64,
    max_sequence: u64,
    healthy: bool,
}

impl Default for SegmentInspection {
    fn default() -> Self {
        Self {
            records: 0,
            bytes: 0,
            max_sequence: 0,
            healthy: true,
        }
    }
}

fn inspect_segment(directory: &Path, path: &Path) -> SegmentInspection {
    let Ok(Some(metadata)) = safe_segment_metadata(directory, path) else {
        return SegmentInspection::default();
    };
    if metadata.len() > MAX_SEGMENT_BYTES {
        return SegmentInspection {
            records: 0,
            bytes: metadata.len(),
            max_sequence: 0,
            healthy: false,
        };
    }
    let Ok((records, healthy)) = read_segment_inspected(directory, path) else {
        return SegmentInspection {
            records: 0,
            bytes: metadata.len(),
            max_sequence: 0,
            healthy: false,
        };
    };
    SegmentInspection {
        records: records.len(),
        bytes: metadata.len(),
        max_sequence: records
            .iter()
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0),
        healthy,
    }
}

fn read_segment(
    directory: &Path,
    path: &Path,
) -> Result<Vec<YichenDiagnosticRecord>, &'static str> {
    let (records, healthy) = read_segment_inspected(directory, path)?;
    Ok(if healthy { records } else { Vec::new() })
}

fn read_segment_inspected(
    directory: &Path,
    path: &Path,
) -> Result<(Vec<YichenDiagnosticRecord>, bool), &'static str> {
    let Some(file) = open_segment_for_read(directory, path)? else {
        return Ok((Vec::new(), true));
    };
    let Ok(metadata) = file.metadata() else {
        return Ok((Vec::new(), false));
    };
    if metadata.len() > MAX_SEGMENT_BYTES {
        return Ok((Vec::new(), false));
    }
    let mut records = Vec::new();
    let mut healthy = true;
    for line in BufReader::new(file).split(b'\n') {
        let Ok(line) = line else {
            healthy = false;
            break;
        };
        if line.is_empty() {
            continue;
        }
        if line.len() > YICHEN_DIAGNOSTIC_MAX_RECORD_BYTES {
            healthy = false;
            continue;
        }
        let Ok(record) = serde_json::from_slice::<YichenDiagnosticRecord>(&line) else {
            healthy = false;
            continue;
        };
        if record.validate().is_ok() {
            records.push(record);
        } else {
            healthy = false;
        }
    }
    Ok((records, healthy))
}

fn ensure_storage_directory(logs_directory: &Path, directory: &Path) -> Result<(), &'static str> {
    #[cfg(windows)]
    verify_windows_path_components(logs_directory)?;
    ensure_directory(logs_directory, true)?;
    #[cfg(windows)]
    verify_windows_path_components(logs_directory)?;
    if directory.parent() != Some(logs_directory) {
        return Err(DIAGNOSTICS_PATH_UNSAFE);
    }
    ensure_directory(directory, true)?;
    let canonical_logs = fs::canonicalize(logs_directory).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
    let canonical_directory = fs::canonicalize(directory).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
    if canonical_directory.parent() != Some(canonical_logs.as_path()) {
        return Err(DIAGNOSTICS_PATH_UNSAFE);
    }
    Ok(())
}

#[cfg(windows)]
fn verify_windows_path_components(path: &Path) -> Result<(), &'static str> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        // The verbatim prefix alone is not a metadata-addressable path and
        // the root directory is framework-owned. Only inspect user-controlled
        // path segments for reparse-point escape attempts.
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata_is_link_or_reparse(&metadata) => {
                return Err(DIAGNOSTICS_PATH_UNSAFE);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return Err(DIAGNOSTICS_WRITE_FAILED),
        }
    }
    Ok(())
}

fn ensure_directory(path: &Path, create: bool) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => verify_directory_metadata(&metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            fs::create_dir_all(path).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
            let metadata = fs::symlink_metadata(path).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
            verify_directory_metadata(&metadata)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DIAGNOSTICS_WRITE_FAILED),
    }
}

fn verify_directory_metadata(metadata: &Metadata) -> Result<(), &'static str> {
    if metadata_is_link_or_reparse(metadata) {
        return Err(DIAGNOSTICS_PATH_UNSAFE);
    }
    if !metadata.is_dir() {
        return Err(DIAGNOSTICS_WRITE_FAILED);
    }
    Ok(())
}

fn safe_segment_metadata(directory: &Path, path: &Path) -> Result<Option<Metadata>, &'static str> {
    if path.parent() != Some(directory) {
        return Err(DIAGNOSTICS_PATH_UNSAFE);
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(DIAGNOSTICS_WRITE_FAILED),
    };
    verify_segment_metadata(&metadata)?;
    verify_canonical_segment(directory, path)?;
    Ok(Some(metadata))
}

fn safe_segment_len(directory: &Path, path: &Path) -> Result<Option<u64>, &'static str> {
    safe_segment_metadata(directory, path).map(|metadata| metadata.map(|value| value.len()))
}

fn verify_segment_metadata(metadata: &Metadata) -> Result<(), &'static str> {
    if metadata_is_link_or_reparse(metadata) {
        return Err(DIAGNOSTICS_PATH_UNSAFE);
    }
    if !metadata.is_file() {
        return Err(DIAGNOSTICS_WRITE_FAILED);
    }
    Ok(())
}

fn verify_canonical_segment(directory: &Path, path: &Path) -> Result<(), &'static str> {
    let canonical_directory = fs::canonicalize(directory).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
    let canonical_path = fs::canonicalize(path).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
    if canonical_path.parent() != Some(canonical_directory.as_path()) {
        return Err(DIAGNOSTICS_PATH_UNSAFE);
    }
    Ok(())
}

fn open_segment_for_read(directory: &Path, path: &Path) -> Result<Option<File>, &'static str> {
    if safe_segment_metadata(directory, path)?.is_none() {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    configure_no_follow(&mut options);
    let file = options.open(path).map_err(map_open_error)?;
    verify_segment_metadata(&file.metadata().map_err(|_| DIAGNOSTICS_WRITE_FAILED)?)?;
    verify_canonical_segment(directory, path)?;
    Ok(Some(file))
}

fn open_segment_for_append(directory: &Path, path: &Path) -> Result<File, &'static str> {
    for _ in 0..2 {
        let exists = safe_segment_metadata(directory, path)?.is_some();
        let mut options = OpenOptions::new();
        options.append(true).write(true);
        if exists {
            configure_no_follow(&mut options);
        } else {
            options.create_new(true);
            configure_no_follow(&mut options);
        }
        match options.open(path) {
            Ok(file) => {
                verify_segment_metadata(&file.metadata().map_err(|_| DIAGNOSTICS_WRITE_FAILED)?)?;
                verify_canonical_segment(directory, path)?;
                return Ok(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && !exists => continue,
            Err(error) => return Err(map_open_error(error)),
        }
    }
    Err(DIAGNOSTICS_WRITE_FAILED)
}

fn rollback_segment_to_len(
    directory: &Path,
    path: &Path,
    original_len: u64,
) -> Result<(), &'static str> {
    let Some(metadata) = safe_segment_metadata(directory, path)? else {
        return Err(DIAGNOSTICS_WRITE_FAILED);
    };
    if metadata.len() < original_len {
        return Err(DIAGNOSTICS_WRITE_FAILED);
    }
    let mut options = OpenOptions::new();
    options.write(true);
    configure_no_follow(&mut options);
    let file = options.open(path).map_err(map_open_error)?;
    verify_segment_metadata(&file.metadata().map_err(|_| DIAGNOSTICS_WRITE_FAILED)?)?;
    file.set_len(original_len)
        .map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
    file.sync_data().map_err(|_| DIAGNOSTICS_WRITE_FAILED)
}

fn safe_remove_segment(directory: &Path, path: &Path) -> Result<(), &'static str> {
    if safe_segment_metadata(directory, path)?.is_none() {
        return Ok(());
    }
    fs::remove_file(path).map_err(|_| DIAGNOSTICS_WRITE_FAILED)
}

fn safe_rename_segment(
    directory: &Path,
    source: &Path,
    destination: &Path,
) -> Result<(), &'static str> {
    if safe_segment_metadata(directory, source)?.is_none() {
        return Err(DIAGNOSTICS_WRITE_FAILED);
    }
    if safe_segment_metadata(directory, destination)?.is_some() {
        return Err(DIAGNOSTICS_WRITE_FAILED);
    }
    fs::rename(source, destination).map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
    let _ = safe_segment_metadata(directory, destination)?;
    Ok(())
}

fn recover_rotation(directory: &Path) -> Result<(), &'static str> {
    let active = directory.join(ACTIVE_FILE_NAME);
    let rotated = directory.join(ROTATED_FILE_NAME);
    let backup = directory.join(ROTATED_BACKUP_FILE_NAME);
    let backup_exists = safe_segment_len(directory, &backup)?.is_some();
    if !backup_exists {
        return Ok(());
    }
    if safe_segment_len(directory, &rotated)?.is_some() {
        safe_remove_segment(directory, &backup)
    } else {
        let _ = safe_segment_len(directory, &active)?;
        safe_rename_segment(directory, &backup, &rotated)
    }
}

fn map_open_error(_error: io::Error) -> &'static str {
    DIAGNOSTICS_WRITE_FAILED
}

fn configure_no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
}

fn metadata_is_link_or_reparse(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[tauri::command]
pub fn yichen_diagnostics_append(
    identity: State<'_, DesktopIdentityState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<YichenDiagnosticAppendRequest>,
) -> Result<CommandResponseEnvelope<YichenDiagnosticRecord>, &'static str> {
    require_diagnostics_authenticated(identity.is_authenticated()?)?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != YICHEN_DIAGNOSTIC_APPEND_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "yichen.diagnostics_request_invalid")?;
    let response_trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let record = diagnostics.append_request(request.payload)?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, record)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn yichen_diagnostics_recent(
    identity: State<'_, DesktopIdentityState>,
    diagnostics: State<'_, DesktopDiagnosticsState>,
    request: CommandEnvelope<YichenDiagnosticRecentRequest>,
) -> Result<CommandResponseEnvelope<YichenDiagnosticRecentResult>, &'static str> {
    require_diagnostics_authenticated(identity.is_authenticated()?)?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != YICHEN_DIAGNOSTIC_RECENT_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "yichen.diagnostics_request_invalid")?;
    let response_trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result = YichenDiagnosticRecentResult {
        records: diagnostics.recent(request.payload.limit)?,
    };
    result
        .validate()
        .map_err(|_| "yichen.diagnostics_response_invalid")?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenSupportLogsRequest {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SupportFolderStatus {
    OpenRequested,
    NotFound,
    UnsafePath,
    Unavailable,
    WriteFailed,
    OpenFailed,
    ScopeChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SupportCopyStatus {
    Copied,
    NotFound,
    Incomplete,
    UnsafePath,
    Unavailable,
    WriteFailed,
    ScopeChanged,
    NotAttempted,
}

#[derive(Serialize)]
pub(crate) struct OpenSupportLogsResult {
    date: String,
    folder: SupportFolderStatus,
    yichen: SupportCopyStatus,
    beichen: SupportCopyStatus,
    workbench: SupportCopyStatus,
    yichen_warning_code: Option<&'static str>,
    workbench_warning_code: Option<&'static str>,
}

impl OpenSupportLogsResult {
    fn new(date: chrono::NaiveDate) -> Self {
        Self {
            date: date.to_string(),
            folder: SupportFolderStatus::Unavailable,
            yichen: SupportCopyStatus::NotAttempted,
            beichen: SupportCopyStatus::NotAttempted,
            workbench: SupportCopyStatus::NotAttempted,
            yichen_warning_code: None,
            workbench_warning_code: None,
        }
    }

    fn scope_changed(&mut self) {
        self.folder = SupportFolderStatus::ScopeChanged;
        for status in [&mut self.yichen, &mut self.beichen, &mut self.workbench] {
            if *status == SupportCopyStatus::NotAttempted {
                *status = SupportCopyStatus::ScopeChanged;
            }
        }
    }
}

#[tauri::command]
pub(crate) async fn yichen_support_logs_open(
    caller: Webview,
    request: CommandEnvelope<OpenSupportLogsRequest>,
) -> Result<CommandResponseEnvelope<OpenSupportLogsResult>, &'static str> {
    crate::standard_tasks::require_local_owner_webview(&caller, SUPPORT_LOG_OWNER_SURFACE_REQUIRED)?;
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != OPEN_SUPPORT_LOGS_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let app = caller.app_handle().clone();
    let admitted = app.state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let trace = request.trace.child(random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let guard = || {
            crate::standard_tasks::require_local_owner_webview(&caller, SUPPORT_LOG_OWNER_SURFACE_REQUIRED)?;
            identity.check_interconnect_scope(&admitted)
        };
        let now = chrono::Local::now();
        let diagnostics = app.state::<DesktopDiagnosticsState>();
        let host_log = diagnostics.support_log();
        let workbench_log = diagnostics.workbench_support_log();
        let mut result = OpenSupportLogsResult::new(now.date_naive());
        if guard().is_err() {
            result.scope_changed();
        } else {
            let logs_directory = {
                let store = diagnostics.store.lock().map_err(|_| DIAGNOSTICS_WRITE_FAILED)?;
                store.logs_directory.clone()
            };
            let beichen = app.state::<DesktopBeichenState>();
            let coordinator = BeichenRecoveryCoordinator::new(
                beichen.data_root(), &admitted.native.owner_person_id,
            ).ok();
            let beichen_directory = coordinator.as_ref()
                .map(|coordinator| coordinator.canonical_root().join(BEICHEN_SUPPORT_DIRECTORY));
            let suffix = random_hex(8)?;
            result = support_export::export_daily(
                &logs_directory,
                support_export::Sources {
                    yichen: host_log.directory(),
                    beichen: beichen_directory.as_deref(),
                    workbench: workbench_log.directory(),
                },
                now,
                &suffix,
                &guard,
                open_support_folder,
            );
        }
        result.yichen_warning_code = host_log.warning_code();
        result.workbench_warning_code = workbench_log.warning_code();
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }).await.map_err(|_| "yichen.support_log_worker_unavailable")?
}

fn open_support_folder(path: &Path) -> Result<(), &'static str> {
    #[cfg(windows)]
    {
        yichen_platform_windows::WindowsResourceLocationOpener::new()
            .open_directory(path)
            .map_err(|_| "yichen.support_log_folder_open_failed")
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        std::process::Command::new(opener).arg(path).spawn()
            .map(|_| ())
            .map_err(|_| "yichen.support_log_folder_open_failed")
    }
}

fn require_diagnostics_authenticated(authenticated: bool) -> Result<(), &'static str> {
    if authenticated {
        Ok(())
    } else {
        Err("identity.authentication_required")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "yichen-diagnostics-test-{}-{sequence}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("test root");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn support_export_command_rejects_renderer_paths_identity_and_date() {
        assert!(serde_json::from_value::<OpenSupportLogsRequest>(json!({})).is_ok());
        for field in ["path", "paths", "directory", "person_id", "owner_person_id", "date", "timezone"] {
            let mut payload = json!({});
            payload[field] = json!("renderer value");
            assert!(serde_json::from_value::<OpenSupportLogsRequest>(payload).is_err());
        }
    }

    #[test]
    fn request_schema_rejects_content_paths_secrets_and_unknown_codes() {
        for forbidden in ["message", "path", "secret", "error", "content"] {
            let mut value = json!({
                "contract_version": 1,
                "code": "component.render_failed",
                "correlation_id": "a".repeat(32),
                "trace_id": null,
                "component_id": null,
                "instance_id": null,
                "cause_code": null
            });
            value
                .as_object_mut()
                .expect("request object")
                .insert(forbidden.to_owned(), json!("must-not-persist"));
            assert!(
                serde_json::from_value::<YichenDiagnosticAppendRequest>(value).is_err(),
                "forbidden field {forbidden}"
            );
        }
        assert!(
            serde_json::from_value::<YichenDiagnosticAppendRequest>(json!({
                "contract_version": 1,
                "code": "component.raw_exception",
                "correlation_id": "a".repeat(32),
                "trace_id": null,
                "component_id": null,
                "instance_id": null,
                "cause_code": null
            }))
            .is_err()
        );
    }

    #[test]
    #[cfg(windows)]
    fn verbatim_windows_paths_do_not_fail_on_the_drive_prefix() {
        let root = TestRoot::new();
        let logs = root.0.canonicalize().expect("canonical logs directory");
        assert!(
            logs.as_os_str().to_string_lossy().starts_with(r"\\?\"),
            "canonical Windows paths use the verbatim prefix"
        );
        assert_eq!(
            ensure_storage_directory(&logs, &logs.join("yichen")),
            Ok(())
        );
    }

    #[test]
    fn signed_out_callers_cannot_append_or_read_the_diagnostic_ledger() {
        assert_eq!(
            require_diagnostics_authenticated(false),
            Err("identity.authentication_required")
        );
        assert_eq!(require_diagnostics_authenticated(true), Ok(()));
    }

    #[test]
    fn records_are_safe_structured_and_component_ids_are_bounded() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        let record = state
            .record(
                YichenDiagnosticCode::ComponentRenderFailed,
                Some("yichen.journal"),
            )
            .expect("record");
        let value = serde_json::to_value(&record).expect("json");
        assert_eq!(value["code"], "component.render_failed");
        assert_eq!(value["subsystem"], "component_runtime");
        assert_eq!(value["operation"], "render");
        assert_eq!(value["phase"], "runtime");
        assert_eq!(value["result"], "failed");
        assert_eq!(value["retryable"], true);
        assert_eq!(value["correlation_id"].as_str().map(str::len), Some(32));
        assert_eq!(value["component_id"], "yichen.journal");
        assert!(value["instance_id"].is_null());
        assert!(value["cause_code"].is_null());
        for forbidden in ["message", "path", "secret", "error", "content"] {
            assert!(value.get(forbidden).is_none());
        }
        assert_eq!(
            state.record(
                YichenDiagnosticCode::ComponentRenderFailed,
                Some("C:\\private\\token.txt")
            ),
            Err("yichen.diagnostics_record_invalid")
        );
    }

    #[test]
    fn stable_instance_and_cause_codes_distinguish_control_failures() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        let metadata = state
            .record_with_context(
                YichenDiagnosticCode::ComponentInstanceControlFailed,
                Some("yichen.journal"),
                Some("instance-01"),
                Some("aabbccddeeff00112233445566778899"),
                Some("component.metadata_write_failed"),
            )
            .expect("metadata failure record");
        let cleanup = state
            .record_with_context(
                YichenDiagnosticCode::ComponentInstanceControlFailed,
                Some("yichen.journal"),
                Some("instance-01"),
                Some("aabbccddeeff00112233445566778899"),
                Some("component.instance_destroy_cleanup_failed"),
            )
            .expect("cleanup failure record");

        assert_eq!(metadata.instance_id.as_deref(), Some("instance-01"));
        assert_eq!(
            metadata.cause_code.as_deref(),
            Some("component.metadata_write_failed")
        );
        assert_eq!(
            cleanup.cause_code.as_deref(),
            Some("component.instance_destroy_cleanup_failed")
        );
        assert_ne!(metadata.cause_code, cleanup.cause_code);
    }

    #[test]
    fn store_rotates_and_keeps_two_bounded_segments() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        for _ in 0..700 {
            state
                .record(YichenDiagnosticCode::ComponentStatusReadFailed, None)
                .expect("bounded append");
        }
        let directory = root.0.join("yichen");
        let active = fs::metadata(directory.join(ACTIVE_FILE_NAME)).expect("active");
        let rotated = fs::metadata(directory.join(ROTATED_FILE_NAME)).expect("rotated");
        assert!(active.len() <= MAX_SEGMENT_BYTES);
        assert!(rotated.len() <= MAX_SEGMENT_BYTES);
        let recent = state
            .recent(YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS)
            .expect("recent");
        assert!(recent.len() <= usize::from(YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS));
        assert_eq!(recent.first().map(|record| record.sequence), Some(700));
        assert!(
            recent
                .windows(2)
                .all(|pair| pair[0].sequence > pair[1].sequence)
        );
    }

    #[test]
    fn write_failure_returns_a_stable_error_without_panicking() {
        let root = TestRoot::new();
        let blocked = root.0.join("not-a-directory");
        fs::write(&blocked, b"blocked").expect("blocking file");
        let state = DesktopDiagnosticsState::new(&blocked);
        assert_eq!(
            state.record(YichenDiagnosticCode::ComponentRenderFailed, None),
            Err("yichen.diagnostics_write_failed")
        );
    }

    #[test]
    fn successful_startup_checkpoints_flush_without_forcing_disk_sync() {
        assert_eq!(
            write_durability(YichenDiagnosticResult::Succeeded),
            DiagnosticWriteDurability::Flush
        );
        assert_eq!(
            write_durability(YichenDiagnosticResult::Failed),
            DiagnosticWriteDurability::SyncData
        );
        assert_eq!(
            write_durability(YichenDiagnosticResult::Degraded),
            DiagnosticWriteDurability::SyncData
        );
    }

    #[test]
    fn corrupt_or_oversized_segments_are_discarded_without_blocking_new_records() {
        let root = TestRoot::new();
        let directory = root.0.join("yichen");
        fs::create_dir_all(&directory).expect("diagnostics directory");
        fs::write(
            directory.join(ACTIVE_FILE_NAME),
            vec![b'x'; usize::try_from(MAX_SEGMENT_BYTES).expect("bound") + 1],
        )
        .expect("oversized active");
        fs::write(directory.join(ROTATED_FILE_NAME), b"{not-json}\n").expect("corrupt rotated");

        let state = DesktopDiagnosticsState::new(&root.0);
        let appended = state
            .record(YichenDiagnosticCode::ComponentHandoffFailed, None)
            .expect("self-healing append");
        assert_eq!(appended.sequence, 1);
        let active = fs::metadata(directory.join(ACTIVE_FILE_NAME)).expect("repaired active");
        assert!(active.len() < MAX_SEGMENT_BYTES);
        let recent = state.recent(10).expect("lossy recent");
        assert_eq!(recent, vec![appended]);
    }

    #[test]
    fn failed_durability_rolls_back_only_the_attempted_record() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        let first = state
            .record(YichenDiagnosticCode::ComponentStatusReadFailed, None)
            .expect("first durable record");
        let active = root.0.join("yichen").join(ACTIVE_FILE_NAME);
        let before = fs::read(&active).expect("active before failpoint");

        state.fail_next(DiagnosticsFailpoint::AfterWrite);
        assert_eq!(
            state.record(YichenDiagnosticCode::ComponentRenderFailed, None),
            Err(DIAGNOSTICS_WRITE_FAILED)
        );
        assert_eq!(fs::read(&active).expect("active after rollback"), before);
        assert_eq!(
            state.recent(10).expect("records after rollback"),
            vec![first]
        );

        let second = state
            .record(YichenDiagnosticCode::ComponentRenderFailed, None)
            .expect("append after rollback");
        assert_eq!(second.sequence, 2);
    }

    #[test]
    fn failed_rotation_commit_restores_both_existing_segments() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        let directory = root.0.join("yichen");
        let rotated = directory.join(ROTATED_FILE_NAME);
        let mut successful = 0_u64;
        while !rotated.exists() {
            state
                .record(YichenDiagnosticCode::ComponentStatusReadFailed, None)
                .expect("first rotation setup");
            successful += 1;
        }

        state.fail_next(DiagnosticsFailpoint::RotationCommit);
        loop {
            match state.record(YichenDiagnosticCode::ComponentStatusReadFailed, None) {
                Ok(record) => successful = record.sequence,
                Err(error) => {
                    assert_eq!(error, DIAGNOSTICS_WRITE_FAILED);
                    break;
                }
            }
        }

        let preserved = state
            .recent(YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS)
            .expect("history after failed rotation");
        assert_eq!(
            preserved.first().map(|record| record.sequence),
            Some(successful)
        );
        assert_eq!(
            preserved.len(),
            usize::try_from(successful).expect("bounded setup")
        );
        assert!(!directory.join(ROTATED_BACKUP_FILE_NAME).exists());
        let next = state
            .record(YichenDiagnosticCode::ComponentStatusReadFailed, None)
            .expect("retry rotation");
        assert_eq!(next.sequence, successful + 1);
    }

    #[cfg(unix)]
    #[test]
    fn segment_symlink_cannot_redirect_append_or_recent_reads() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        let external = root.0.with_extension("external-segment");
        let sentinel = b"external diagnostic sentinel";
        fs::write(&external, sentinel).expect("external segment");
        let active = root.0.join("yichen").join(ACTIVE_FILE_NAME);
        create_file_symlink(&external, &active).expect("file symlink fixture");

        assert_eq!(
            state.record(YichenDiagnosticCode::ComponentRenderFailed, None),
            Err(DIAGNOSTICS_PATH_UNSAFE)
        );
        assert_eq!(state.recent(10), Err(DIAGNOSTICS_PATH_UNSAFE));
        assert_eq!(
            fs::read(&external).expect("external remains readable"),
            sentinel
        );
        let _ = fs::remove_file(active);
        let _ = fs::remove_file(external);
    }

    #[cfg(windows)]
    #[test]
    fn segment_reparse_directory_cannot_redirect_append_or_recent_reads() {
        let root = TestRoot::new();
        let state = DesktopDiagnosticsState::new(&root.0);
        let external = root.0.with_extension("external-segment-directory");
        fs::create_dir_all(&external).expect("external segment directory");
        fs::write(external.join("sentinel"), b"external sentinel").expect("sentinel");
        let active = root.0.join("yichen").join(ACTIVE_FILE_NAME);
        create_directory_reparse_fixture(&external, &active).expect("segment reparse fixture");

        assert_eq!(
            state.record(YichenDiagnosticCode::ComponentRenderFailed, None),
            Err(DIAGNOSTICS_PATH_UNSAFE)
        );
        assert_eq!(state.recent(10), Err(DIAGNOSTICS_PATH_UNSAFE));
        assert_eq!(
            fs::read(external.join("sentinel")).expect("external sentinel"),
            b"external sentinel"
        );
        let _ = fs::remove_dir(active);
        let _ = fs::remove_dir_all(external);
    }

    #[test]
    fn diagnostics_directory_symlink_or_junction_is_rejected() {
        let root = TestRoot::new();
        let external = root.0.with_extension("external-directory");
        fs::create_dir_all(&external).expect("external directory");
        let directory = root.0.join("yichen");
        create_directory_reparse_fixture(&external, &directory).expect("directory reparse fixture");
        let state = DesktopDiagnosticsState::new(&root.0);

        assert_eq!(
            state.record(YichenDiagnosticCode::ComponentRenderFailed, None),
            Err(DIAGNOSTICS_PATH_UNSAFE)
        );
        assert_eq!(state.recent(10), Err(DIAGNOSTICS_PATH_UNSAFE));
        assert!(!external.join(ACTIVE_FILE_NAME).exists());
        let _ = fs::remove_dir(directory);
        let _ = fs::remove_dir_all(external);
    }

    #[cfg(windows)]
    #[test]
    fn diagnostics_logs_ancestor_junction_is_rejected() {
        let root = TestRoot::new();
        let external = root.0.with_extension("external-ancestor");
        let external_logs = external.join("logs");
        fs::create_dir_all(&external_logs).expect("external ancestor");
        let ancestor = root.0.join("ancestor-junction");
        create_directory_reparse_fixture(&external, &ancestor).expect("ancestor junction fixture");
        let redirected_logs = ancestor.join("logs");
        let state = DesktopDiagnosticsState::new(&redirected_logs);

        assert_eq!(
            state.record(YichenDiagnosticCode::ComponentRenderFailed, None),
            Err(DIAGNOSTICS_PATH_UNSAFE)
        );
        assert!(!external_logs.join("yichen").exists());
        let _ = fs::remove_dir(ancestor);
        let _ = fs::remove_dir_all(external);
    }

    #[cfg(unix)]
    fn create_file_symlink(source: &Path, target: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(source, target)
    }

    #[cfg(unix)]
    fn create_directory_reparse_fixture(source: &Path, target: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(source, target)
    }

    #[cfg(windows)]
    fn create_directory_reparse_fixture(source: &Path, target: &Path) -> io::Result<()> {
        let output = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(target)
            .arg(source)
            .output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(String::from_utf8_lossy(&output.stderr)))
        }
    }
}
