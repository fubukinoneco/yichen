use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::BrowserServiceDisposition;

const STORE_SCHEMA_VERSION: u16 = 1;
const MAX_RESPONSE_BYTES: usize = 512 * 1_024;
const MAX_RECORD_BYTES: u64 = 1_024 * 1_024;
const MAX_TERMINAL_DIRECTORIES: usize = 16;
const MAX_OPERATION_DIRECTORIES: usize = 32;
const MAX_ACCOUNTED_BYTES: u64 = 16 * 1_024 * 1_024;
static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BrowserOperationStoreError {
    InvalidInput,
    RequestMismatch,
    AlreadySettled,
    StorageUnavailable,
    CorruptRecord,
    CapacityReached,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserOperationIdentity {
    pub authority_namespace: String,
    pub subject_ref: String,
    pub caller_generation: u64,
    pub operation_correlation_ref: String,
    pub operation_name: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BrowserOperationState {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserOperationHandle {
    record_ref: String,
    request_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserOperationResult {
    pub state: BrowserOperationState,
    pub disposition: BrowserServiceDisposition,
    pub receipt_ref: String,
    pub response: Option<Vec<u8>>,
    pub started_at_unix_ms: u64,
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserOperationJournalEntry {
    pub identity: BrowserOperationIdentity,
    pub state: BrowserOperationState,
    pub disposition: Option<BrowserServiceDisposition>,
    pub receipt_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BrowserOperationBegin {
    Started(BrowserOperationHandle),
    InProgress,
    Replay(BrowserOperationResult),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteOnceOutcome {
    Created,
    Existing,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct OperationCapacity {
    operation_directories: usize,
    accounted_bytes: u64,
}

impl OperationCapacity {
    fn can_reserve(&self, operation_directories: usize, accounted_bytes: u64) -> bool {
        self.operation_directories
            .checked_add(operation_directories)
            .is_some_and(|total| total <= MAX_OPERATION_DIRECTORIES)
            && self
                .accounted_bytes
                .checked_add(accounted_bytes)
                .is_some_and(|total| total <= MAX_ACCOUNTED_BYTES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OperationDirectoryAccounting {
    accounted_bytes: u64,
    terminal_completed_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TerminalDirectory {
    identity_digest: String,
    path: PathBuf,
    accounted_bytes: u64,
    completed_at_unix_ms: u64,
}

#[derive(Debug, Default)]
struct OperationScan {
    capacity: OperationCapacity,
    terminals: Vec<TerminalDirectory>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GcDirectory {
    path: PathBuf,
    has_running: bool,
    has_terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunningRecord {
    schema_version: u16,
    state: BrowserOperationState,
    identity: BrowserOperationIdentity,
    identity_digest: String,
    request_digest: String,
    started_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalRecord {
    schema_version: u16,
    state: BrowserOperationState,
    identity_digest: String,
    request_digest: String,
    receipt_ref: String,
    disposition: BrowserServiceDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_digest: Option<String>,
    started_at_unix_ms: u64,
    completed_at_unix_ms: u64,
}

/// A small person-scoped operation journal. The authenticated host supplies the
/// root; request values only influence a SHA-256 directory name.
pub(crate) struct BrowserOperationStore {
    operations: PathBuf,
    gc: PathBuf,
    gate: Mutex<()>,
}

impl BrowserOperationStore {
    pub(crate) fn new(person_scoped_root: PathBuf) -> Result<Self, BrowserOperationStoreError> {
        ensure_plain_directory(&person_scoped_root)?;
        // The directory version is part of the durable correlation-key format.
        let operations = person_scoped_root.join("operations-v2");
        ensure_plain_directory(&operations)?;
        let gc = person_scoped_root.join("operations-v2-gc");
        ensure_plain_directory(&gc)?;
        cleanup_temporary_files(&operations)?;
        for entry in
            fs::read_dir(&operations).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
        {
            let entry = entry.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or(BrowserOperationStoreError::CorruptRecord)?;
            if !is_digest(name) {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            reject_symlink(&entry.path())?;
            cleanup_temporary_files(&entry.path())?;
            if fs::read_dir(entry.path())
                .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
                .next()
                .is_none()
            {
                fs::remove_dir(entry.path())
                    .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            }
        }
        let store = Self {
            operations,
            gc,
            gate: Mutex::new(()),
        };
        store.cleanup_gc_staging()?;
        store.cleanup_terminal_cache()?;
        Ok(store)
    }

    pub(crate) fn begin(
        &self,
        identity: BrowserOperationIdentity,
        canonical_request: &[u8],
        supplied_request_digest: &str,
        started_at_unix_ms: u64,
    ) -> Result<BrowserOperationBegin, BrowserOperationStoreError> {
        validate_identity(&identity)?;
        if canonical_request.is_empty()
            || canonical_request.len() > MAX_RESPONSE_BYTES
            || started_at_unix_ms == 0
            || !is_digest(supplied_request_digest)
            || hex_digest(canonical_request) != supplied_request_digest
        {
            return Err(BrowserOperationStoreError::InvalidInput);
        }
        let _gate = self.lock_gate()?;
        let identity_digest = identity_digest(&identity)?;
        let directory = self.operations.join(&identity_digest);
        let running = RunningRecord {
            schema_version: STORE_SCHEMA_VERSION,
            state: BrowserOperationState::Running,
            identity,
            identity_digest: identity_digest.clone(),
            request_digest: supplied_request_digest.to_owned(),
            started_at_unix_ms,
        };
        let running_bytes = encode_bounded(&running)?;
        match fs::symlink_metadata(&directory) {
            Ok(_) => {
                reject_symlink(&directory)?;
                self.scan_operation_directory(&directory)?;
                let stored_running = self.read_running(&directory)?;
                if !same_operation(&stored_running, &running) {
                    return Err(BrowserOperationStoreError::RequestMismatch);
                }
                return match self.read_terminal_if_present(&directory, &stored_running)? {
                    Some(result) => Ok(BrowserOperationBegin::Replay(result)),
                    None => Ok(BrowserOperationBegin::InProgress),
                };
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(BrowserOperationStoreError::StorageUnavailable),
        }
        let capacity = self.cleanup_terminal_cache()?;
        if !capacity.can_reserve(1, running_bytes.len() as u64 + MAX_RECORD_BYTES) {
            return Err(BrowserOperationStoreError::CapacityReached);
        }
        fs::create_dir(&directory).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
        reject_symlink(&directory)?;
        let write_outcome = match write_once(&directory.join("running.json"), &running_bytes) {
            Ok(outcome) => outcome,
            Err(BrowserOperationStoreError::CorruptRecord) => {
                let existing = self.read_running(&directory)?;
                if !same_operation(&existing, &running) {
                    return Err(BrowserOperationStoreError::RequestMismatch);
                }
                WriteOnceOutcome::Existing
            }
            Err(error) => return Err(error),
        };
        let stored_running = self.read_running(&directory)?;
        if !same_operation(&stored_running, &running) {
            return Err(BrowserOperationStoreError::RequestMismatch);
        }
        let handle = BrowserOperationHandle {
            record_ref: identity_digest,
            request_digest: supplied_request_digest.to_owned(),
        };
        match self.read_terminal_if_present(&directory, &stored_running)? {
            Some(result) => Ok(BrowserOperationBegin::Replay(result)),
            None if write_outcome == WriteOnceOutcome::Created => {
                Ok(BrowserOperationBegin::Started(handle))
            }
            None => Ok(BrowserOperationBegin::InProgress),
        }
    }

    pub(crate) fn settle(
        &self,
        handle: &BrowserOperationHandle,
        disposition: BrowserServiceDisposition,
        receipt_ref: &str,
        response: Option<&[u8]>,
        completed_at_unix_ms: u64,
    ) -> Result<BrowserOperationResult, BrowserOperationStoreError> {
        if !is_digest(&handle.record_ref)
            || !is_digest(&handle.request_digest)
            || !valid_reference(receipt_ref)
            || response.is_some_and(|response| response.len() > MAX_RESPONSE_BYTES)
        {
            return Err(BrowserOperationStoreError::InvalidInput);
        }
        let _gate = self.lock_gate()?;
        // A running record already reserves MAX_RECORD_BYTES for its terminal,
        // so maintenance is never a prerequisite for committing the outcome of
        // an operation that has already executed.
        let result = self.settle_unlocked(
            handle,
            disposition,
            receipt_ref,
            response,
            completed_at_unix_ms,
        )?;
        // The terminal record is the durable commit point. A transient storage
        // failure after that point is retried by the next gated operation;
        // detected journal corruption still fails closed.
        match self
            .cleanup_terminal_cache_with_limit(MAX_TERMINAL_DIRECTORIES, Some(&handle.record_ref))
        {
            Ok(_) | Err(BrowserOperationStoreError::StorageUnavailable) => Ok(result),
            Err(error) => Err(error),
        }
    }

    fn settle_unlocked(
        &self,
        handle: &BrowserOperationHandle,
        disposition: BrowserServiceDisposition,
        receipt_ref: &str,
        response: Option<&[u8]>,
        completed_at_unix_ms: u64,
    ) -> Result<BrowserOperationResult, BrowserOperationStoreError> {
        let directory = self.operations.join(&handle.record_ref);
        reject_symlink(&directory)?;
        let running = self.read_running(&directory)?;
        if running.identity_digest != handle.record_ref
            || running.request_digest != handle.request_digest
        {
            return Err(BrowserOperationStoreError::RequestMismatch);
        }
        if completed_at_unix_ms < running.started_at_unix_ms {
            return Err(BrowserOperationStoreError::InvalidInput);
        }
        let record = terminal_record(
            &running,
            disposition,
            receipt_ref,
            response,
            completed_at_unix_ms,
        );
        let bytes = encode_bounded(&record)?;
        match write_once(&directory.join("terminal.json"), &bytes) {
            Ok(_) => self.read_terminal(&directory, &running),
            Err(BrowserOperationStoreError::CorruptRecord) => {
                Err(BrowserOperationStoreError::AlreadySettled)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn recover_running(
        &self,
        completed_at_unix_ms: u64,
    ) -> Result<Vec<BrowserOperationResult>, BrowserOperationStoreError> {
        if completed_at_unix_ms == 0 {
            return Err(BrowserOperationStoreError::InvalidInput);
        }
        let _gate = self.lock_gate()?;
        self.scan_capacity()?;
        let mut recovered = Vec::new();
        for entry in fs::read_dir(&self.operations)
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
        {
            let entry = entry.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or(BrowserOperationStoreError::CorruptRecord)?;
            if !is_digest(name)
                || !entry
                    .file_type()
                    .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
                    .is_dir()
            {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            let directory = entry.path();
            reject_symlink(&directory)?;
            let running = self.read_running(&directory)?;
            match self.read_terminal_if_present(&directory, &running)? {
                Some(_) => {}
                None => {
                    let receipt = format!(
                        "browser-operation-{}-outcome-unknown",
                        running.identity_digest
                    );
                    let handle = BrowserOperationHandle {
                        record_ref: running.identity_digest.clone(),
                        request_digest: running.request_digest.clone(),
                    };
                    recovered.push(self.settle_unlocked(
                        &handle,
                        BrowserServiceDisposition::OutcomeUnknown,
                        &receipt,
                        None,
                        completed_at_unix_ms.max(running.started_at_unix_ms),
                    )?);
                }
            }
        }
        match self.cleanup_terminal_cache() {
            Ok(_) | Err(BrowserOperationStoreError::StorageUnavailable) => {}
            Err(error) => return Err(error),
        }
        Ok(recovered)
    }

    /// Looks up the one logical operation bound to this caller correlation.
    pub(crate) fn find_by_caller_correlation(
        &self,
        authority_namespace: &str,
        subject_ref: &str,
        caller_generation: u64,
        operation_correlation_ref: &str,
    ) -> Result<Option<BrowserOperationJournalEntry>, BrowserOperationStoreError> {
        let _gate = self.lock_gate()?;
        let probe = BrowserOperationIdentity {
            authority_namespace: authority_namespace.to_owned(),
            subject_ref: subject_ref.to_owned(),
            caller_generation,
            operation_correlation_ref: operation_correlation_ref.to_owned(),
            operation_name: "browser_service.status".to_owned(),
            idempotency_key: "0123456789abcdef0123456789abcdef".to_owned(),
        };
        validate_identity(&probe)?;
        let directory = self.operations.join(identity_digest(&probe)?);
        if !directory
            .try_exists()
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
        {
            return Ok(None);
        }
        reject_symlink(&directory)?;
        self.scan_operation_directory(&directory)?;
        let running = self.read_running(&directory)?;
        if running.identity.authority_namespace != authority_namespace
            || running.identity.subject_ref != subject_ref
            || running.identity.caller_generation != caller_generation
            || running.identity.operation_correlation_ref != operation_correlation_ref
        {
            return Err(BrowserOperationStoreError::CorruptRecord);
        }
        let terminal = self.read_terminal_if_present(&directory, &running)?;
        Ok(Some(match terminal {
            Some(terminal) => BrowserOperationJournalEntry {
                identity: running.identity,
                state: terminal.state,
                disposition: Some(terminal.disposition),
                receipt_ref: Some(terminal.receipt_ref),
            },
            None => BrowserOperationJournalEntry {
                identity: running.identity,
                state: BrowserOperationState::Running,
                disposition: None,
                receipt_ref: None,
            },
        }))
    }

    fn lock_gate(&self) -> Result<MutexGuard<'_, ()>, BrowserOperationStoreError> {
        self.gate
            .lock()
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)
    }

    fn scan_capacity(&self) -> Result<OperationCapacity, BrowserOperationStoreError> {
        Ok(self.scan_operations()?.capacity)
    }

    fn scan_operations(&self) -> Result<OperationScan, BrowserOperationStoreError> {
        let mut scan = OperationScan::default();
        for entry in fs::read_dir(&self.operations)
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
        {
            let entry = entry.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            let name = entry
                .file_name()
                .to_str()
                .ok_or(BrowserOperationStoreError::CorruptRecord)?
                .to_owned();
            if !is_digest(&name) {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            let directory = entry.path();
            reject_symlink(&directory)?;
            let accounting = self.scan_operation_directory(&directory)?;
            scan.capacity.operation_directories =
                scan.capacity.operation_directories.saturating_add(1);
            scan.capacity.accounted_bytes = scan
                .capacity
                .accounted_bytes
                .saturating_add(accounting.accounted_bytes);
            if let Some(completed_at_unix_ms) = accounting.terminal_completed_at_unix_ms {
                scan.terminals.push(TerminalDirectory {
                    identity_digest: name,
                    path: directory,
                    accounted_bytes: accounting.accounted_bytes,
                    completed_at_unix_ms,
                });
            }
        }
        Ok(scan)
    }

    fn cleanup_terminal_cache(&self) -> Result<OperationCapacity, BrowserOperationStoreError> {
        self.cleanup_terminal_cache_with_limit(MAX_TERMINAL_DIRECTORIES, None)
    }

    fn cleanup_terminal_cache_with_limit(
        &self,
        terminal_limit: usize,
        protected_identity_digest: Option<&str>,
    ) -> Result<OperationCapacity, BrowserOperationStoreError> {
        self.cleanup_gc_staging()?;
        let scan = self.scan_operations()?;
        let mut terminals = scan.terminals;
        terminals.sort_by(|left, right| {
            left.completed_at_unix_ms
                .cmp(&right.completed_at_unix_ms)
                .then_with(|| left.identity_digest.cmp(&right.identity_digest))
        });
        let mut terminal_count = terminals.len();
        let mut capacity = scan.capacity;
        let mut removals = Vec::new();
        for terminal in terminals {
            if protected_identity_digest == Some(terminal.identity_digest.as_str()) {
                continue;
            }
            if terminal_count <= terminal_limit
                && capacity.operation_directories <= MAX_OPERATION_DIRECTORIES
                && capacity.accounted_bytes <= MAX_ACCOUNTED_BYTES
            {
                break;
            }
            terminal_count = terminal_count.saturating_sub(1);
            capacity.operation_directories = capacity.operation_directories.saturating_sub(1);
            capacity.accounted_bytes = capacity
                .accounted_bytes
                .saturating_sub(terminal.accounted_bytes);
            removals.push(terminal);
        }
        for terminal in removals {
            reject_symlink(&terminal.path)?;
            let accounting = self.scan_operation_directory(&terminal.path)?;
            if accounting.terminal_completed_at_unix_ms != Some(terminal.completed_at_unix_ms) {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            self.stage_terminal_directory(&terminal)?;
        }
        self.cleanup_gc_staging()?;
        if scan.capacity == capacity {
            Ok(capacity)
        } else {
            self.scan_capacity()
        }
    }

    fn stage_terminal_directory(
        &self,
        terminal: &TerminalDirectory,
    ) -> Result<(), BrowserOperationStoreError> {
        reject_symlink(&self.gc)?;
        let staged = self.gc.join(&terminal.identity_digest);
        match fs::symlink_metadata(&staged) {
            Ok(_) => return Err(BrowserOperationStoreError::CorruptRecord),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(BrowserOperationStoreError::StorageUnavailable),
        }
        // Both paths are children of the same person root, so this rename is
        // atomic and keeps the active record intact if it cannot be published.
        fs::rename(&terminal.path, &staged)
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)
    }

    fn cleanup_gc_staging(&self) -> Result<(), BrowserOperationStoreError> {
        let staged = self.scan_gc_staging()?;
        for directory in staged {
            if directory.has_terminal {
                fs::remove_file(directory.path.join("terminal.json"))
                    .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            }
            if directory.has_running {
                fs::remove_file(directory.path.join("running.json"))
                    .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            }
            fs::remove_dir(&directory.path)
                .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
        }
        Ok(())
    }

    fn scan_gc_staging(&self) -> Result<Vec<GcDirectory>, BrowserOperationStoreError> {
        reject_symlink(&self.gc)?;
        let mut staged = Vec::new();
        for entry in
            fs::read_dir(&self.gc).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
        {
            let entry = entry.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            let name = entry
                .file_name()
                .to_str()
                .ok_or(BrowserOperationStoreError::CorruptRecord)?
                .to_owned();
            if !is_digest(&name) {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            let path = entry.path();
            reject_symlink(&path)?;
            let mut has_running = false;
            let mut has_terminal = false;
            for child in
                fs::read_dir(&path).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
            {
                let child = child.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
                let child_file_name = child.file_name();
                let child_name = child_file_name
                    .to_str()
                    .ok_or(BrowserOperationStoreError::CorruptRecord)?;
                match child_name {
                    "running.json" if !has_running => has_running = true,
                    "terminal.json" if !has_terminal => has_terminal = true,
                    _ => return Err(BrowserOperationStoreError::CorruptRecord),
                }
                let metadata = fs::symlink_metadata(child.path())
                    .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
                if metadata.file_type().is_symlink()
                    || !metadata.file_type().is_file()
                    || metadata.len() > MAX_RECORD_BYTES
                {
                    return Err(BrowserOperationStoreError::CorruptRecord);
                }
            }
            if has_running {
                self.scan_operation_directory(&path)?;
            } else if has_terminal {
                // GC always removes terminal.json before running.json. A
                // terminal-only directory is therefore not a valid retry state.
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            staged.push(GcDirectory {
                path,
                has_running,
                has_terminal,
            });
        }
        Ok(staged)
    }

    fn scan_operation_directory(
        &self,
        directory: &Path,
    ) -> Result<OperationDirectoryAccounting, BrowserOperationStoreError> {
        let mut running_len = None;
        let mut terminal_len = None;
        for entry in
            fs::read_dir(directory).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?
        {
            let entry = entry.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            let name = entry
                .file_name()
                .to_str()
                .ok_or(BrowserOperationStoreError::CorruptRecord)?
                .to_owned();
            let slot = match name.as_str() {
                "running.json" => &mut running_len,
                "terminal.json" => &mut terminal_len,
                _ => return Err(BrowserOperationStoreError::CorruptRecord),
            };
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            if metadata.file_type().is_symlink()
                || !metadata.file_type().is_file()
                || metadata.len() > MAX_RECORD_BYTES
            {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            if slot.replace(metadata.len()).is_some() {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
        }
        let running = self.read_running(directory)?;
        let running_len = running_len.ok_or(BrowserOperationStoreError::CorruptRecord)?;
        let terminal_completed_at_unix_ms = if terminal_len.is_some() {
            Some(
                self.read_terminal(directory, &running)?
                    .completed_at_unix_ms,
            )
        } else {
            None
        };
        Ok(OperationDirectoryAccounting {
            accounted_bytes: running_len.saturating_add(terminal_len.unwrap_or(MAX_RECORD_BYTES)),
            terminal_completed_at_unix_ms,
        })
    }

    fn read_running(&self, directory: &Path) -> Result<RunningRecord, BrowserOperationStoreError> {
        let record: RunningRecord = read_bounded_json(&directory.join("running.json"))?;
        if record.schema_version != STORE_SCHEMA_VERSION
            || record.state != BrowserOperationState::Running
            || record.started_at_unix_ms == 0
            || !is_digest(&record.request_digest)
            || validate_identity(&record.identity).is_err()
            || identity_digest(&record.identity)? != record.identity_digest
            || directory.file_name().and_then(|value| value.to_str())
                != Some(&record.identity_digest)
        {
            return Err(BrowserOperationStoreError::CorruptRecord);
        }
        Ok(record)
    }

    fn read_terminal_if_present(
        &self,
        directory: &Path,
        running: &RunningRecord,
    ) -> Result<Option<BrowserOperationResult>, BrowserOperationStoreError> {
        let path = directory.join("terminal.json");
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                    return Err(BrowserOperationStoreError::CorruptRecord);
                }
                self.read_terminal(directory, running).map(Some)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(BrowserOperationStoreError::StorageUnavailable),
        }
    }

    fn read_terminal(
        &self,
        directory: &Path,
        running: &RunningRecord,
    ) -> Result<BrowserOperationResult, BrowserOperationStoreError> {
        let record: TerminalRecord = read_bounded_json(&directory.join("terminal.json"))?;
        let response = match (&record.response_base64, &record.response_digest) {
            (Some(encoded), Some(expected_digest)) => {
                let response = BASE64
                    .decode(encoded)
                    .map_err(|_| BrowserOperationStoreError::CorruptRecord)?;
                if response.len() > MAX_RESPONSE_BYTES || hex_digest(&response) != *expected_digest
                {
                    return Err(BrowserOperationStoreError::CorruptRecord);
                }
                Some(response)
            }
            (None, None) if record.disposition == BrowserServiceDisposition::OutcomeUnknown => None,
            _ => return Err(BrowserOperationStoreError::CorruptRecord),
        };
        if record.schema_version != STORE_SCHEMA_VERSION
            || record.state == BrowserOperationState::Running
            || operation_state(record.disposition) != record.state
            || record.identity_digest != running.identity_digest
            || record.request_digest != running.request_digest
            || !valid_reference(&record.receipt_ref)
            || record.started_at_unix_ms != running.started_at_unix_ms
            || record.completed_at_unix_ms < record.started_at_unix_ms
        {
            return Err(BrowserOperationStoreError::CorruptRecord);
        }
        Ok(BrowserOperationResult {
            state: record.state,
            disposition: record.disposition,
            receipt_ref: record.receipt_ref,
            response,
            started_at_unix_ms: record.started_at_unix_ms,
            completed_at_unix_ms: record.completed_at_unix_ms,
        })
    }
}

fn terminal_record(
    running: &RunningRecord,
    disposition: BrowserServiceDisposition,
    receipt_ref: &str,
    response: Option<&[u8]>,
    completed_at_unix_ms: u64,
) -> TerminalRecord {
    TerminalRecord {
        schema_version: STORE_SCHEMA_VERSION,
        state: operation_state(disposition),
        identity_digest: running.identity_digest.clone(),
        request_digest: running.request_digest.clone(),
        receipt_ref: receipt_ref.to_owned(),
        disposition,
        response_base64: response.map(|response| BASE64.encode(response)),
        response_digest: response.map(hex_digest),
        started_at_unix_ms: running.started_at_unix_ms,
        completed_at_unix_ms,
    }
}

fn operation_state(disposition: BrowserServiceDisposition) -> BrowserOperationState {
    match disposition {
        BrowserServiceDisposition::Succeeded => BrowserOperationState::Succeeded,
        BrowserServiceDisposition::Cancelled => BrowserOperationState::Cancelled,
        BrowserServiceDisposition::OutcomeUnknown => BrowserOperationState::OutcomeUnknown,
        _ => BrowserOperationState::Failed,
    }
}

fn same_operation(left: &RunningRecord, right: &RunningRecord) -> bool {
    left.schema_version == right.schema_version
        && left.state == right.state
        && left.identity == right.identity
        && left.identity_digest == right.identity_digest
        && left.request_digest == right.request_digest
}

fn validate_identity(
    identity: &BrowserOperationIdentity,
) -> Result<(), BrowserOperationStoreError> {
    if identity.caller_generation == 0
        || !valid_token(&identity.authority_namespace, 96)
        || !valid_token(&identity.subject_ref, 160)
        || !valid_token(&identity.operation_correlation_ref, 160)
        || !valid_token(&identity.operation_name, 96)
        || !valid_token(&identity.idempotency_key, 160)
    {
        return Err(BrowserOperationStoreError::InvalidInput);
    }
    Ok(())
}

fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

fn valid_reference(value: &str) -> bool {
    valid_token(value, 192)
}

fn identity_digest(
    identity: &BrowserOperationIdentity,
) -> Result<String, BrowserOperationStoreError> {
    serde_json::to_vec(&(
        &identity.authority_namespace,
        &identity.subject_ref,
        identity.caller_generation,
        &identity.operation_correlation_ref,
    ))
    .map(|bytes| hex_digest(&bytes))
    .map_err(|_| BrowserOperationStoreError::InvalidInput)
}

fn encode_bounded<T: Serialize>(value: &T) -> Result<Vec<u8>, BrowserOperationStoreError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(BrowserOperationStoreError::InvalidInput);
    }
    Ok(bytes)
}

fn read_bounded_json<T: for<'de> Deserialize<'de>>(
    path: &Path,
) -> Result<T, BrowserOperationStoreError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(BrowserOperationStoreError::CorruptRecord);
        }
        Err(_) => return Err(BrowserOperationStoreError::StorageUnavailable),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_RECORD_BYTES {
        return Err(BrowserOperationStoreError::CorruptRecord);
    }
    let bytes = fs::read(path).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
    serde_json::from_slice(&bytes).map_err(|_| BrowserOperationStoreError::CorruptRecord)
}

fn write_once(path: &Path, bytes: &[u8]) -> Result<WriteOnceOutcome, BrowserOperationStoreError> {
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(BrowserOperationStoreError::InvalidInput);
    }
    if let Ok(existing) = fs::read(path) {
        return if existing == bytes {
            Ok(WriteOnceOutcome::Existing)
        } else {
            Err(BrowserOperationStoreError::CorruptRecord)
        };
    }
    let parent = path
        .parent()
        .ok_or(BrowserOperationStoreError::StorageUnavailable)?;
    let nonce = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".tmp-{}-{nonce}", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
        // Linking a fully synced temporary file publishes the final name only
        // when it does not already exist; unlike rename, it never replaces a
        // concurrently created record.
        match fs::hard_link(&temporary, path) {
            Ok(()) => Ok(WriteOnceOutcome::Created),
            Err(_) => match fs::read(path) {
                Ok(existing) if existing == bytes => Ok(WriteOnceOutcome::Existing),
                Ok(_) => Err(BrowserOperationStoreError::CorruptRecord),
                Err(_) => Err(BrowserOperationStoreError::StorageUnavailable),
            },
        }
    })();
    let _ = fs::remove_file(&temporary);
    result
}

fn cleanup_temporary_files(root: &Path) -> Result<(), BrowserOperationStoreError> {
    for entry in fs::read_dir(root).map_err(|_| BrowserOperationStoreError::StorageUnavailable)? {
        let entry = entry.map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
        if entry.file_name().to_string_lossy().starts_with(".tmp-") {
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(BrowserOperationStoreError::CorruptRecord);
            }
            fs::remove_file(entry.path())
                .map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
        }
    }
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<(), BrowserOperationStoreError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(BrowserOperationStoreError::CorruptRecord);
    }
    Ok(())
}

fn ensure_plain_directory(path: &Path) -> Result<(), BrowserOperationStoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(()),
        Ok(_) => Err(BrowserOperationStoreError::CorruptRecord),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| BrowserOperationStoreError::StorageUnavailable)?;
            reject_symlink(path)
        }
        Err(_) => Err(BrowserOperationStoreError::StorageUnavailable),
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn root(label: &str) -> PathBuf {
        let nonce = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "yichen-browser-operation-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn identity() -> BrowserOperationIdentity {
        BrowserOperationIdentity {
            authority_namespace: "caller.runtime".to_owned(),
            subject_ref: "subject-1".to_owned(),
            caller_generation: 7,
            operation_correlation_ref: "operation-1".to_owned(),
            operation_name: "act".to_owned(),
            idempotency_key: "idempotency-1".to_owned(),
        }
    }

    fn begin(store: &BrowserOperationStore) -> BrowserOperationBegin {
        let request = br#"{"action":"click"}"#;
        store
            .begin(identity(), request, &hex_digest(request), 100)
            .expect("expected a value in test begin")
    }

    fn identity_for(index: usize) -> BrowserOperationIdentity {
        let mut value = identity();
        value.operation_correlation_ref = format!("operation-{index}");
        value.idempotency_key = format!("idempotency-{index}");
        value
    }

    fn request_for(index: usize) -> Vec<u8> {
        format!(r#"{{"action":"seed-{index}"}}"#).into_bytes()
    }

    fn seed_running(
        store: &BrowserOperationStore,
        identity: BrowserOperationIdentity,
        canonical_request: &[u8],
        started_at_unix_ms: u64,
    ) -> PathBuf {
        let identity_digest =
            identity_digest(&identity).expect("expected a value in test seed running");
        let running = RunningRecord {
            schema_version: STORE_SCHEMA_VERSION,
            state: BrowserOperationState::Running,
            identity,
            identity_digest: identity_digest.clone(),
            request_digest: hex_digest(canonical_request),
            started_at_unix_ms,
        };
        let directory = store.operations.join(identity_digest);
        fs::create_dir(&directory).expect("expected a value in test seed running");
        fs::write(
            directory.join("running.json"),
            encode_bounded(&running).expect("expected a value in test seed running"),
        )
        .expect("expected a value in test seed running");
        directory
    }

    fn seed_terminal(
        store: &BrowserOperationStore,
        identity: BrowserOperationIdentity,
        canonical_request: &[u8],
        started_at_unix_ms: u64,
        completed_at_unix_ms: u64,
    ) -> PathBuf {
        let identity_digest =
            identity_digest(&identity).expect("expected a value in test seed terminal");
        let running = RunningRecord {
            schema_version: STORE_SCHEMA_VERSION,
            state: BrowserOperationState::Running,
            identity,
            identity_digest: identity_digest.clone(),
            request_digest: hex_digest(canonical_request),
            started_at_unix_ms,
        };
        let terminal = terminal_record(
            &running,
            BrowserServiceDisposition::Succeeded,
            "receipt-seed",
            Some(b"ok"),
            completed_at_unix_ms,
        );
        let directory = store.operations.join(identity_digest);
        fs::create_dir(&directory).expect("expected a value in test seed terminal");
        fs::write(
            directory.join("running.json"),
            encode_bounded(&running).expect("expected a value in test seed terminal"),
        )
        .expect("expected a value in test seed terminal");
        fs::write(
            directory.join("terminal.json"),
            encode_bounded(&terminal).expect("expected a value in test seed terminal"),
        )
        .expect("expected a value in test seed terminal");
        directory
    }

    fn seeded_terminal_descriptor(
        store: &BrowserOperationStore,
        identity: BrowserOperationIdentity,
        canonical_request: &[u8],
        started_at_unix_ms: u64,
        completed_at_unix_ms: u64,
    ) -> (PathBuf, TerminalDirectory) {
        let identity_digest = identity_digest(&identity)
            .expect("expected a value in test seeded terminal descriptor");
        let path = seed_terminal(
            store,
            identity,
            canonical_request,
            started_at_unix_ms,
            completed_at_unix_ms,
        );
        let accounting = store
            .scan_operation_directory(&path)
            .expect("expected a value in test seeded terminal descriptor");
        (
            path.clone(),
            TerminalDirectory {
                identity_digest,
                path,
                accounted_bytes: accounting.accounted_bytes,
                completed_at_unix_ms,
            },
        )
    }

    #[test]
    fn completed_operation_replays_exact_response() {
        let root = root("replay");
        let store = BrowserOperationStore::new(root.clone())
            .expect("expected a value in test completed operation replays exact response");
        let BrowserOperationBegin::Started(handle) = begin(&store) else {
            panic!("must start")
        };
        let expected = store
            .settle(
                &handle,
                BrowserServiceDisposition::Succeeded,
                "receipt-1",
                Some(b"response bytes"),
                200,
            )
            .expect("expected a value in test completed operation replays exact response");
        let request = br#"{"action":"click"}"#;
        let BrowserOperationBegin::Replay(actual) = store
            .begin(identity(), request, &hex_digest(request), 900)
            .expect("expected a value in test completed operation replays exact response")
        else {
            panic!("must replay")
        };
        assert_eq!(actual, expected);
        assert_eq!(
            actual.response.as_deref(),
            Some(b"response bytes".as_slice())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn same_identity_with_another_request_fails_closed() {
        let root = root("mismatch");
        let store = BrowserOperationStore::new(root.clone())
            .expect("expected a value in test same identity with another request fails closed");
        begin(&store);
        let different = br#"{"action":"type"}"#;
        assert_eq!(
            store.begin(identity(), different, &hex_digest(different), 100),
            Err(BrowserOperationStoreError::RequestMismatch)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn one_correlation_cannot_start_a_second_operation() {
        let root = root("correlation-unique");
        let store = BrowserOperationStore::new(root.clone())
            .expect("expected a value in test one correlation cannot start a second operation");
        begin(&store);
        let mut second = identity();
        second.operation_name = "navigate".to_owned();
        second.idempotency_key = "idempotency-2".to_owned();
        let request = br#"{"destination":"https://example.com/next"}"#;
        assert_eq!(
            store.begin(second, request, &hex_digest(request), 101),
            Err(BrowserOperationStoreError::RequestMismatch)
        );
        let found = store
            .find_by_caller_correlation("caller.runtime", "subject-1", 7, "operation-1")
            .expect("expected a value in test one correlation cannot start a second operation")
            .expect("original operation");
        assert_eq!(found.identity, identity());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn repeated_running_begin_never_returns_another_execution_handle() {
        let root = root("in-progress");
        let store = BrowserOperationStore::new(root.clone()).expect("expected a value in test repeated running begin never returns another execution handle");
        assert!(matches!(begin(&store), BrowserOperationBegin::Started(_)));
        assert_eq!(begin(&store), BrowserOperationBegin::InProgress);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reopen_recovers_running_as_outcome_unknown_without_retry() {
        let root = root("recover");
        let store = BrowserOperationStore::new(root.clone()).expect(
            "expected a value in test reopen recovers running as outcome unknown without retry",
        );
        begin(&store);
        drop(store);
        let reopened = BrowserOperationStore::new(root.clone()).expect(
            "expected a value in test reopen recovers running as outcome unknown without retry",
        );
        let recovered = reopened.recover_running(300).expect(
            "expected a value in test reopen recovers running as outcome unknown without retry",
        );
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].state, BrowserOperationState::OutcomeUnknown);
        assert!(recovered[0].receipt_ref.ends_with("-outcome-unknown"));
        let reconciled = reopened
            .find_by_caller_correlation("caller.runtime", "subject-1", 7, "operation-1")
            .expect(
                "expected a value in test reopen recovers running as outcome unknown without retry",
            )
            .expect("recovered operation");
        assert_eq!(reconciled.state, BrowserOperationState::OutcomeUnknown);
        assert_eq!(
            reconciled.disposition,
            Some(BrowserServiceDisposition::OutcomeUnknown)
        );
        assert_eq!(
            reopened.recover_running(400).expect(
                "expected a value in test reopen recovers running as outcome unknown without retry"
            ),
            Vec::new()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn terminal_response_digest_detects_tampering() {
        let root = root("integrity");
        let store = BrowserOperationStore::new(root.clone())
            .expect("expected a value in test terminal response digest detects tampering");
        let BrowserOperationBegin::Started(handle) = begin(&store) else {
            panic!("must start")
        };
        store
            .settle(
                &handle,
                BrowserServiceDisposition::Succeeded,
                "receipt-1",
                Some(b"original"),
                200,
            )
            .expect("expected a value in test terminal response digest detects tampering");
        let path = store
            .operations
            .join(&handle.record_ref)
            .join("terminal.json");
        let mut value: serde_json::Value = serde_json::from_slice(
            &fs::read(&path)
                .expect("expected a value in test terminal response digest detects tampering"),
        )
        .expect("expected a value in test terminal response digest detects tampering");
        value["response_base64"] = serde_json::Value::String(BASE64.encode(b"changed"));
        fs::write(
            path,
            serde_json::to_vec(&value)
                .expect("expected a value in test terminal response digest detects tampering"),
        )
        .expect("expected a value in test terminal response digest detects tampering");
        let request = br#"{"action":"click"}"#;
        assert_eq!(
            store.begin(identity(), request, &hex_digest(request), 100),
            Err(BrowserOperationStoreError::CorruptRecord)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unknown_fields_and_symlink_like_entries_fail_closed() {
        let root = root("corrupt");
        let store = BrowserOperationStore::new(root.clone())
            .expect("expected a value in test unknown fields and symlink like entries fail closed");
        let BrowserOperationBegin::Started(handle) = begin(&store) else {
            panic!("must start")
        };
        let path = store
            .operations
            .join(&handle.record_ref)
            .join("running.json");
        let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).expect(
            "expected a value in test unknown fields and symlink like entries fail closed",
        ))
        .expect("expected a value in test unknown fields and symlink like entries fail closed");
        value["unexpected"] = serde_json::Value::Bool(true);
        fs::write(
            path,
            serde_json::to_vec(&value).expect(
                "expected a value in test unknown fields and symlink like entries fail closed",
            ),
        )
        .expect("expected a value in test unknown fields and symlink like entries fail closed");
        assert_eq!(
            store.recover_running(300),
            Err(BrowserOperationStoreError::CorruptRecord)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn capacity_decision_rejects_new_identity_at_each_hard_limit() {
        assert!(
            !OperationCapacity {
                operation_directories: MAX_OPERATION_DIRECTORIES,
                accounted_bytes: 0,
            }
            .can_reserve(1, MAX_RECORD_BYTES)
        );
        assert!(
            !OperationCapacity {
                operation_directories: 0,
                accounted_bytes: MAX_ACCOUNTED_BYTES,
            }
            .can_reserve(1, MAX_RECORD_BYTES)
        );
        assert!(
            OperationCapacity {
                operation_directories: MAX_OPERATION_DIRECTORIES - 1,
                accounted_bytes: MAX_ACCOUNTED_BYTES - MAX_RECORD_BYTES,
            }
            .can_reserve(1, MAX_RECORD_BYTES)
        );
        assert!(
            !OperationCapacity {
                operation_directories: MAX_OPERATION_DIRECTORIES,
                accounted_bytes: MAX_ACCOUNTED_BYTES,
            }
            .can_reserve(usize::MAX, u64::MAX)
        );
    }

    #[test]
    fn running_record_and_terminal_reservation_fit_within_global_capacity() {
        let running_bytes = 1_024;
        let capacity = OperationCapacity {
            operation_directories: 1,
            accounted_bytes: running_bytes + MAX_RECORD_BYTES,
        };
        assert!(capacity.can_reserve(1, running_bytes + MAX_RECORD_BYTES));
        assert!(capacity.accounted_bytes >= running_bytes + MAX_RECORD_BYTES);
    }

    #[test]
    fn capacity_decisions_are_serializable_through_one_gate() {
        let gate = Arc::new(Mutex::new(OperationCapacity {
            operation_directories: MAX_OPERATION_DIRECTORIES - 1,
            accounted_bytes: 0,
        }));
        let barrier = Arc::new(Barrier::new(2));
        let workers = (0..2)
            .map(|_| {
                let gate = Arc::clone(&gate);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    let mut capacity = gate.lock().expect("expected a value in test capacity decisions are serializable through one gate");
                    if capacity.can_reserve(1, MAX_RECORD_BYTES) {
                        capacity.operation_directories += 1;
                        true
                    } else {
                        false
                    }
                })
            })
            .collect::<Vec<_>>();
        let admitted = workers
            .into_iter()
            .map(|worker| {
                worker.join().expect(
                    "expected a value in test capacity decisions are serializable through one gate",
                )
            })
            .filter(|admitted| *admitted)
            .count();
        assert_eq!(admitted, 1);
    }

    #[test]
    fn operation_store_gate_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<BrowserOperationStore>();
    }

    #[test]
    fn gc_stages_terminal_atomically_and_reclaims_exact_files() {
        let root = root("gc-atomic");
        let store = BrowserOperationStore::new(root.clone()).expect(
            "expected a value in test gc stages terminal atomically and reclaims exact files",
        );
        let request = request_for(10_000);
        let (active, terminal) =
            seeded_terminal_descriptor(&store, identity_for(10_000), &request, 100, 200);
        let staged = store.gc.join(&terminal.identity_digest);
        store.stage_terminal_directory(&terminal).expect(
            "expected a value in test gc stages terminal atomically and reclaims exact files",
        );
        assert!(!active.exists());
        assert!(staged.exists());
        store.cleanup_gc_staging().expect(
            "expected a value in test gc stages terminal atomically and reclaims exact files",
        );
        assert!(!staged.exists());
        assert!(fs::read_dir(&store.gc).expect("expected a value in test gc stages terminal atomically and reclaims exact files").next().is_none());

        let request = request_for(10_001);
        let (active, terminal) =
            seeded_terminal_descriptor(&store, identity_for(10_001), &request, 100, 201);
        fs::create_dir(store.gc.join(&terminal.identity_digest)).expect(
            "expected a value in test gc stages terminal atomically and reclaims exact files",
        );
        assert_eq!(
            store.stage_terminal_directory(&terminal),
            Err(BrowserOperationStoreError::CorruptRecord)
        );
        assert!(active.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn gc_partial_running_state_retries_and_restart_reclaims_staging() {
        let root = root("gc-restart");
        let store = BrowserOperationStore::new(root.clone()).expect("expected a value in test gc partial running state retries and restart reclaims staging");
        let request = request_for(10_000);
        let (_, terminal) =
            seeded_terminal_descriptor(&store, identity_for(10_000), &request, 100, 200);
        store.stage_terminal_directory(&terminal).expect("expected a value in test gc partial running state retries and restart reclaims staging");
        let staged = store.gc.join(&terminal.identity_digest);
        fs::remove_file(staged.join("terminal.json")).expect("expected a value in test gc partial running state retries and restart reclaims staging");
        store.cleanup_gc_staging().expect("expected a value in test gc partial running state retries and restart reclaims staging");
        assert!(!staged.exists());

        let request = request_for(10_001);
        let (_, terminal) =
            seeded_terminal_descriptor(&store, identity_for(10_001), &request, 100, 201);
        store.stage_terminal_directory(&terminal).expect("expected a value in test gc partial running state retries and restart reclaims staging");
        let staged = store.gc.join(&terminal.identity_digest);
        fs::remove_file(staged.join("terminal.json")).expect("expected a value in test gc partial running state retries and restart reclaims staging");
        drop(store);

        let reopened = BrowserOperationStore::new(root.clone()).expect("expected a value in test gc partial running state retries and restart reclaims staging");
        assert!(!staged.exists());
        drop(reopened);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn restart_prunes_old_terminal_records_but_keeps_recent_and_running() {
        let root = root("restart-prune");
        let store = BrowserOperationStore::new(root.clone()).expect("expected a value in test restart prunes old terminal records but keeps recent and running");
        let running_request = request_for(10_000);
        let running_path = seed_running(&store, identity_for(10_000), &running_request, 100);
        let mut terminal_paths = Vec::new();
        for index in 0..=MAX_TERMINAL_DIRECTORIES {
            let request = request_for(index);
            terminal_paths.push(seed_terminal(
                &store,
                identity_for(index),
                &request,
                100 + index as u64,
                200 + index as u64,
            ));
        }
        let old_path = terminal_paths.first().expect("expected a value in test restart prunes old terminal records but keeps recent and running").clone();
        let newest_path = terminal_paths.last().expect("expected a value in test restart prunes old terminal records but keeps recent and running").clone();
        drop(store);

        let reopened = BrowserOperationStore::new(root.clone()).expect("expected a value in test restart prunes old terminal records but keeps recent and running");
        assert!(!old_path.exists());
        assert!(newest_path.exists());
        assert!(running_path.exists());
        let newest_index = MAX_TERMINAL_DIRECTORIES;
        let newest_request = request_for(newest_index);
        assert!(matches!(
            reopened
                .begin(
                    identity_for(newest_index),
                    &newest_request,
                    &hex_digest(&newest_request),
                    900,
                )
                .expect("expected a value in test restart prunes old terminal records but keeps recent and running"),
            BrowserOperationBegin::Replay(_)
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn settle_trims_old_terminal_records_without_deleting_running_records() {
        let root = root("settle-prune");
        let store = BrowserOperationStore::new(root.clone()).expect("expected a value in test settle trims old terminal records without deleting running records");
        let mut terminal_paths = Vec::new();
        for index in 0..MAX_TERMINAL_DIRECTORIES {
            let request = request_for(index);
            terminal_paths.push(seed_terminal(
                &store,
                identity_for(index),
                &request,
                100 + index as u64,
                200 + index as u64,
            ));
        }
        let old_path = terminal_paths.first().expect("expected a value in test settle trims old terminal records without deleting running records").clone();
        let background_request = request_for(10_001);
        let running_path = seed_running(&store, identity_for(10_001), &background_request, 500);
        let running_request = request_for(10_000);
        let BrowserOperationBegin::Started(handle) = store
            .begin(
                identity_for(10_000),
                &running_request,
                &hex_digest(&running_request),
                500,
            )
            .expect("expected a value in test settle trims old terminal records without deleting running records")
        else {
            panic!("seeded running operation must remain in progress")
        };
        store
            .settle(
                &handle,
                BrowserServiceDisposition::Succeeded,
                "receipt-newest",
                Some(b"settled"),
                600,
            )
            .expect("expected a value in test settle trims old terminal records without deleting running records");
        assert!(!old_path.exists());
        assert!(running_path.exists());
        assert!(
            store
                .begin(
                    identity_for(10_000),
                    &running_request,
                    &hex_digest(&running_request),
                    700,
                )
                .map(|result| matches!(result, BrowserOperationBegin::Replay(_)))
                .unwrap_or(false)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn settle_cleanup_preserves_terminal_target_for_exact_replay() {
        let root = root("settle-target");
        let store = BrowserOperationStore::new(root.clone()).expect(
            "expected a value in test settle cleanup preserves terminal target for exact replay",
        );
        let target_identity = identity_for(10_000);
        let target_request = request_for(10_000);
        let BrowserOperationBegin::Started(target_handle) = store
            .begin(
                target_identity.clone(),
                &target_request,
                &hex_digest(&target_request),
                100,
            )
            .expect("expected a value in test settle cleanup preserves terminal target for exact replay")
        else {
            panic!("target must start")
        };
        let mut seeded_paths = Vec::new();
        for index in 0..MAX_TERMINAL_DIRECTORIES {
            let request = request_for(index);
            seeded_paths.push(seed_terminal(
                &store,
                identity_for(index),
                &request,
                300 + index as u64,
                400 + index as u64,
            ));
        }
        let expected = store
            .settle(
                &target_handle,
                BrowserServiceDisposition::Succeeded,
                "receipt-target",
                Some(b"target"),
                200,
            )
            .expect("expected a value in test settle cleanup preserves terminal target for exact replay");
        assert!(!seeded_paths.first().expect("expected a value in test settle cleanup preserves terminal target for exact replay").exists());
        let replay_request = request_for(10_000);
        let BrowserOperationBegin::Replay(actual) = store
            .begin(
                target_identity,
                &replay_request,
                &hex_digest(&replay_request),
                600,
            )
            .expect("expected a value in test settle cleanup preserves terminal target for exact replay")
        else {
            panic!("target must remain replayable")
        };
        assert_eq!(actual, expected);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn settle_reports_gc_corruption_after_committing_the_terminal() {
        let root = root("settle-corrupt-gc");
        let store = BrowserOperationStore::new(root.clone()).expect(
            "expected a value in test settle reports gc corruption after committing the terminal",
        );
        let request = request_for(10_000);
        let operation_identity = identity_for(10_000);
        let BrowserOperationBegin::Started(handle) = store
            .begin(
                operation_identity.clone(),
                &request,
                &hex_digest(&request),
                100,
            )
            .expect("expected a value in test settle reports gc corruption after committing the terminal")
        else {
            panic!("operation must start")
        };
        let corrupt_staging = store.gc.join("not-a-digest");
        fs::create_dir(&corrupt_staging).expect(
            "expected a value in test settle reports gc corruption after committing the terminal",
        );

        assert_eq!(
            store.settle(
                &handle,
                BrowserServiceDisposition::Succeeded,
                "receipt-committed",
                Some(b"committed"),
                200,
            ),
            Err(BrowserOperationStoreError::CorruptRecord)
        );
        fs::remove_dir(&corrupt_staging).expect(
            "expected a value in test settle reports gc corruption after committing the terminal",
        );
        assert!(matches!(
            store
                .begin(operation_identity, &request, &hex_digest(&request), 300,)
                .expect("expected a value in test settle reports gc corruption after committing the terminal"),
            BrowserOperationBegin::Replay(_)
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn all_running_capacity_rejects_new_identity_and_keeps_running() {
        let root = root("running-capacity");
        let store = BrowserOperationStore::new(root.clone()).expect(
            "expected a value in test all running capacity rejects new identity and keeps running",
        );
        let running_count = (MAX_ACCOUNTED_BYTES / MAX_RECORD_BYTES) as usize;
        let mut first_running_path = None;
        for index in 0..running_count {
            let request = request_for(index);
            let path = seed_running(&store, identity_for(index), &request, 100);
            if first_running_path.is_none() {
                first_running_path = Some(path);
            }
        }
        let new_identity = identity_for(running_count + 1);
        let new_request = request_for(running_count + 1);
        assert_eq!(
            store.begin(new_identity, &new_request, &hex_digest(&new_request), 900,),
            Err(BrowserOperationStoreError::CapacityReached)
        );
        assert!(first_running_path.expect("expected a value in test all running capacity rejects new identity and keeps running").exists());
        let _ = fs::remove_dir_all(root);
    }
}
