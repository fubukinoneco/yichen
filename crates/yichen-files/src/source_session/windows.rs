use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::Write,
    sync::{Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};
use yichen_file_native::{
    NativeDirectory, NativeError, NativeFile, NativeOverwrite, NativePrivateDirectory,
    ObjectSnapshot, OverwritePhase, OverwriteStep, PrivateStagingFile, WindowsFileIdentity,
};

const MAX_SESSIONS: usize = 128;
const MAX_OPERATIONS: usize = 4_096;
const MAX_STAGED_BYTES: u64 = 2 * NOTEBOOK_SOURCE_MAX_BYTES;
const MAX_JOURNAL_BYTES: u32 = 8_192;
const RECEIPT_DIRECTORY: &str = "notebook-source-receipts-v1";
type Failure = NotebookSourceFailure;

pub struct SourceSessionService {
    registry: Arc<ControlledFileRegistry>,
    receipts: NativePrivateDirectory,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    operations: HashMap<String, Operation>,
}
struct Session {
    authority: SourceSessionAuthority,
    read_reference: String,
    write_reference: Option<String>,
    parent: NativeDirectory,
    name: OsString,
    reader: Option<NativeFile>,
    delivered_prefix: u64,
    snapshot: ObjectSnapshot,
    projection: NotebookSourceOpenResult,
    closed: bool,
    invalid: bool,
}
struct Operation {
    authority: SourceSessionAuthority,
    request: NotebookSourceSaveBeginRequest,
    receipt: NotebookSourceSaveReceipt,
    private: NativePrivateDirectory,
    stage: Option<NativeFile>,
    digest: Sha256,
    source_key: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BeginJournal {
    request: NotebookSourceSaveBeginRequest,
    source_key: String,
}

impl SourceSessionService {
    /// The directory is selected by trusted host profile code, never by IPC.
    pub fn new(
        registry: Arc<ControlledFileRegistry>,
        trusted_receipt_parent: &Path,
    ) -> Result<Self, Failure> {
        let parent = NativeDirectory::open_trusted(trusted_receipt_parent).map_err(|error| {
            #[cfg(test)]
            eprintln!("source_session.fixture phase=trusted_receipt_parent native_error={error:?}");
            map_native(error)
        })?;
        let receipts = private_directory(&parent, RECEIPT_DIRECTORY).inspect_err(|_error| {
            #[cfg(test)]
            eprintln!("source_session.fixture phase=private_receipt_directory failure={_error:?}");
        })?;
        Ok(Self {
            registry,
            receipts,
            state: Mutex::new(State::default()),
        })
    }
    fn state(&self) -> Result<MutexGuard<'_, State>, Failure> {
        self.state.lock().map_err(|_| Failure::IoUnavailable)
    }

    pub fn open(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceOpenRequest,
        now: u64,
    ) -> Result<NotebookSourceOpenResult, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let mut state = self.state()?;
        let registry = self.registry.state().map_err(map_file)?;
        let (parent, name, mut reader) = open_reference(
            &registry,
            authority,
            &request.read_reference_id,
            FileReferenceCapability::Read,
            now,
        )?;
        let snapshot = reader.snapshot().map_err(map_native)?;
        check_size(snapshot.length)?;
        let mut write_failure = if let Some(reference) = &request.write_reference_id {
            let (write_parent, write_name, file) = open_reference(
                &registry,
                authority,
                reference,
                FileReferenceCapability::Write,
                now,
            )?;
            let actual = file.snapshot().map_err(map_native)?;
            if actual != snapshot
                || write_parent.snapshot().map_err(map_native)?.identity
                    != parent.snapshot().map_err(map_native)?.identity
                || !yichen_file_native::equivalent_existing_names(&wide(&write_name), &wide(&name))
                    .map_err(map_native)?
            {
                return Err(Failure::SourceChanged);
            }
            if snapshot.attributes & (0x1 | 0x200 | 0x800 | 0x1000 | 0x4000) != 0 {
                Some(Failure::WriteProtectionUnavailable)
            } else {
                None
            }
        } else {
            Some(Failure::PermissionDenied)
        };
        if write_failure.is_none() && source_has_pending_effect(&parent, snapshot) {
            write_failure = Some(Failure::WriteProtectionUnavailable);
        }
        if let Some(existing) = state.sessions.values().find(|existing| {
            !existing.closed
                && !existing.invalid
                && existing.authority == *authority
                && existing.snapshot.identity == snapshot.identity
                && existing.snapshot.creation_time == snapshot.creation_time
                && existing.read_reference == request.read_reference_id
                && existing.write_reference == request.write_reference_id
        }) {
            if existing.snapshot != snapshot {
                return Err(Failure::SourceChanged);
            }
            return Ok(existing.projection.clone());
        }
        if state.sessions.len() >= MAX_SESSIONS {
            return Err(Failure::LimitExceeded);
        }
        let digest = hash_file(&mut reader, snapshot)?;
        let session_id = random_id("notebook-source")?;
        let result = NotebookSourceOpenResult {
            session_id: session_id.clone(),
            display_name: yichen_file_native::display_name(&name),
            baseline: baseline(snapshot.length, digest)?,
            save_supported: write_failure.is_none(),
            save_unavailable_reason: write_failure,
        };
        state.sessions.insert(
            session_id,
            Session {
                authority: authority.clone(),
                read_reference: request.read_reference_id.clone(),
                write_reference: request.write_reference_id.clone(),
                parent,
                name,
                reader: Some(reader),
                delivered_prefix: 0,
                snapshot,
                projection: result.clone(),
                closed: false,
                invalid: false,
            },
        );
        Ok(result)
    }

    pub fn read(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceReadRequest,
        now: u64,
    ) -> Result<NotebookSourceReadResult, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let mut state = self.state()?;
        let session = session_mut(&mut state, authority, &request.session_id)?;
        if request.baseline_id != session.projection.baseline.version_id {
            return Err(Failure::SourceChanged);
        }
        let registry = self.registry.state().map_err(map_file)?;
        check_reference(
            &registry,
            authority,
            &session.read_reference,
            FileReferenceCapability::Read,
            now,
        )?;
        if request.offset > session.snapshot.length {
            return Err(Failure::InvalidRequest);
        }
        if session.reader.is_none() {
            let mut reader = session
                .parent
                .open_file(&session.name, false)
                .map_err(map_native)?;
            if reader.snapshot().map_err(map_native)? != session.snapshot
                || hex_digest(hash_file(&mut reader, session.snapshot)?)
                    != session.projection.baseline.sha256
            {
                session.invalid = true;
                return Err(Failure::SourceChanged);
            }
            session.reader = Some(reader);
        }
        let count =
            (session.snapshot.length - request.offset).min(u64::from(request.max_bytes)) as u32;
        let bytes = session
            .reader
            .as_mut()
            .ok_or(Failure::IoUnavailable)?
            .read_range(session.snapshot, request.offset, count)
            .map_err(map_native)?;
        let end_of_file = request.offset + bytes.len() as u64 == session.snapshot.length;
        if request.offset <= session.delivered_prefix {
            session.delivered_prefix = session
                .delivered_prefix
                .max(request.offset + bytes.len() as u64);
        }
        // Retain one exact handle across the stream. The final chunk releases
        // it so ordinary external editors are not locked for the editing lifetime.
        if end_of_file {
            session.reader = None;
        }
        Ok(NotebookSourceReadResult {
            session_id: request.session_id.clone(),
            baseline_id: request.baseline_id.clone(),
            offset: request.offset,
            bytes,
            end_of_file,
        })
    }

    pub fn validate_opened_binding(
        &self,
        authority: &SourceSessionAuthority,
        session_id: &str,
        request: &NotebookSourceOpenRequest,
        now: u64,
    ) -> Result<NotebookSourceOpenResult, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let mut state = self.state()?;
        let session = session_mut(&mut state, authority, session_id)?;
        if session.delivered_prefix != session.snapshot.length {
            return Err(Failure::OperationConflict);
        }
        let registry = self.registry.state().map_err(map_file)?;
        check_reference(
            &registry,
            authority,
            &session.read_reference,
            FileReferenceCapability::Read,
            now,
        )?;
        if let Some(write) = &session.write_reference {
            check_reference(
                &registry,
                authority,
                write,
                FileReferenceCapability::Write,
                now,
            )?;
        }
        // A reused module keeps its original leases. The new ticket's leases
        // must still resolve to the exact same entity/version, not merely the
        // same path or a renderer-reported source key.
        let (_, _, read) = open_reference(
            &registry,
            authority,
            &request.read_reference_id,
            FileReferenceCapability::Read,
            now,
        )?;
        if read.snapshot().map_err(map_native)? != session.snapshot {
            return Err(Failure::SourceChanged);
        }
        if let Some(write) = &request.write_reference_id {
            let (_, _, write) = open_reference(
                &registry,
                authority,
                write,
                FileReferenceCapability::Write,
                now,
            )?;
            if write.snapshot().map_err(map_native)? != session.snapshot {
                return Err(Failure::SourceChanged);
            }
        }
        Ok(session.projection.clone())
    }

    pub fn save_begin(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceSaveBeginRequest,
        now: u64,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let key = operation_key(authority, &request.operation_id);
        let mut state = self.state()?;
        if let Some(operation) = state.operations.get(&key) {
            check_operation(operation, authority, &request.session_id)?;
            if operation.request != *request {
                return Err(Failure::OperationConflict);
            }
            return Ok(operation.receipt.clone());
        }
        if let Some(journal) = read_json::<BeginJournal>(&self.receipts, &format!("{key}-begin"))? {
            if journal.request != *request {
                return Err(Failure::OperationConflict);
            }
            return self.persisted_status(
                authority,
                &NotebookSourceSaveCommitRequest {
                    session_id: request.session_id.clone(),
                    operation_id: request.operation_id.clone(),
                },
            );
        }
        if state.operations.len() >= MAX_OPERATIONS {
            return Err(Failure::LimitExceeded);
        }
        let reserved: u64 = state
            .operations
            .values()
            .filter(|operation| {
                matches!(
                    operation.receipt.state,
                    NotebookSourceSaveState::Staging
                        | NotebookSourceSaveState::Committing
                        | NotebookSourceSaveState::EffectUncertain
                )
            })
            .map(|operation| operation.request.byte_length)
            .sum();
        if reserved
            .checked_add(request.byte_length)
            .is_none_or(|total| total > MAX_STAGED_BYTES)
        {
            return Err(Failure::LimitExceeded);
        }
        if state.operations.values().any(|operation| {
            operation.request.session_id == request.session_id
                && matches!(
                    operation.receipt.state,
                    NotebookSourceSaveState::Staging
                        | NotebookSourceSaveState::Committing
                        | NotebookSourceSaveState::EffectUncertain
                )
        }) {
            return Err(Failure::OperationConflict);
        }
        let session = session_mut(&mut state, authority, &request.session_id)?;
        if request.expected_baseline_id != session.projection.baseline.version_id {
            return Err(Failure::SourceChanged);
        }
        if !session.projection.save_supported {
            return Err(session
                .projection
                .save_unavailable_reason
                .unwrap_or(Failure::PermissionDenied));
        }
        let registry = self.registry.state().map_err(map_file)?;
        check_session_references(&registry, authority, session, now)?;
        verify_write_target(&registry, authority, session, now)?;
        let source_key = source_key(session.snapshot);
        let private = private_directory(
            &session.parent,
            &format!(".yichen-notebook-source-{source_key}"),
        )?;
        if read_json::<serde_json::Value>(&private, "pending")?.is_some() {
            return Err(Failure::WriteProtectionUnavailable);
        }
        let stage = private
            .create_staging(&format!("{key}-stage"))
            .map_err(map_native)?;
        let receipt = NotebookSourceSaveReceipt {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            state: NotebookSourceSaveState::Staging,
            accepted_bytes: 0,
            byte_length: request.byte_length,
            baseline: None,
            failure: None,
            recovery_required: false,
        };
        put_json(
            &self.receipts,
            &format!("{key}-begin"),
            &BeginJournal {
                request: request.clone(),
                source_key: source_key.clone(),
            },
        )?;
        state.operations.insert(
            key,
            Operation {
                authority: authority.clone(),
                request: request.clone(),
                receipt: receipt.clone(),
                private,
                stage: Some(stage),
                digest: Sha256::new(),
                source_key,
            },
        );
        Ok(receipt)
    }

    pub fn save_chunk(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceSaveChunkRequest,
        now: u64,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let key = operation_key(authority, &request.operation_id);
        let mut state = self.state()?;
        let session = session_mut(&mut state, authority, &request.session_id)?;
        let registry = self.registry.state().map_err(map_file)?;
        check_session_references(&registry, authority, session, now)?;
        let operation = state.operations.get_mut(&key).ok_or(Failure::NotFound)?;
        check_operation(operation, authority, &request.session_id)?;
        if operation.receipt.state != NotebookSourceSaveState::Staging {
            return Err(Failure::OperationConflict);
        }
        let end = request
            .offset
            .checked_add(request.bytes.len() as u64)
            .ok_or(Failure::LimitExceeded)?;
        if end > operation.request.byte_length {
            return Err(Failure::LimitExceeded);
        }
        let stage = operation.stage.as_mut().ok_or(Failure::IoUnavailable)?;
        if request.offset < operation.receipt.accepted_bytes {
            if end > operation.receipt.accepted_bytes {
                return Err(Failure::OperationConflict);
            }
            let snapshot = stage.snapshot().map_err(map_native)?;
            if stage
                .read_range(snapshot, request.offset, request.bytes.len() as u32)
                .map_err(map_native)?
                != request.bytes
            {
                return Err(Failure::OperationConflict);
            }
            return Ok(operation.receipt.clone());
        }
        if request.offset != operation.receipt.accepted_bytes {
            return Err(Failure::OperationConflict);
        }
        stage
            .write_range(request.offset, &request.bytes)
            .map_err(map_native)?;
        operation.digest.update(&request.bytes);
        operation.receipt.accepted_bytes = end;
        Ok(operation.receipt.clone())
    }

    pub fn save_commit(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceSaveCommitRequest,
        gate: &mut impl SourceCommitGate,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let key = operation_key(authority, &request.operation_id);
        let mut state = self.state()?;
        let Some(mut operation) = state.operations.remove(&key) else {
            return self.persisted_status(authority, request);
        };
        let result =
            self.commit_operation(&mut state, authority, request, &key, &mut operation, gate);
        state.operations.insert(key, operation);
        result
    }
    fn commit_operation(
        &self,
        state: &mut State,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceSaveCommitRequest,
        key: &str,
        operation: &mut Operation,
        gate: &mut impl SourceCommitGate,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        check_operation(operation, authority, &request.session_id)?;
        if operation.receipt.state != NotebookSourceSaveState::Staging {
            return Ok(operation.receipt.clone());
        }
        if operation.receipt.accepted_bytes != operation.request.byte_length {
            return Err(Failure::OperationConflict);
        }
        if hex_digest(operation.digest.clone().finalize().into()) != operation.request.sha256 {
            return self.finish_failure(key, operation, Failure::IntegrityMismatch);
        }
        let session = session_mut(state, authority, &request.session_id)?;
        if session.projection.baseline.version_id != operation.request.expected_baseline_id {
            return self.finish_failure(key, operation, Failure::SourceChanged);
        }
        let registry = self.registry.state().map_err(map_file)?;
        if let Err(error) = check_session_references(&registry, authority, session, now()?)
            .and_then(|()| verify_write_target(&registry, authority, session, now()?))
        {
            return self.finish_failure(key, operation, error);
        }
        let stage = operation.stage.as_mut().ok_or(Failure::IoUnavailable)?;
        stage.sync().map_err(map_native)?;
        let stage_snapshot = stage.snapshot().map_err(map_native)?;
        if stage_snapshot.length != operation.request.byte_length
            || hex_digest(hash_file(stage, stage_snapshot)?) != operation.request.sha256
        {
            return self.finish_failure(key, operation, Failure::IntegrityMismatch);
        }
        // A create-new marker is shared by every session of this exact source.
        // A crash leaves it behind and future writers refuse, rather than
        // guessing that an interrupted original-stream write had no effect.
        let mut marker = match create_json(
            &operation.private,
            "pending",
            &serde_json::json!({"operation": key, "source": operation.source_key}),
        ) {
            Ok(marker) => marker,
            Err(error) => return self.finish_failure(key, operation, error),
        };
        operation.receipt.state = NotebookSourceSaveState::Committing;
        if put_json(&self.receipts, &format!("{key}-commit"), &operation.receipt).is_err() {
            let _ = marker.try_remove_owned();
            return self.finish_failure(key, operation, Failure::IoUnavailable);
        }
        session.reader = None;
        let mut overwrite = None;
        let acquired = gate.run(&mut || {
            check_session_references(&registry, authority, session, now()?)?;
            overwrite = Some(
                operation
                    .private
                    .begin_overwrite(
                        &session.parent,
                        &session.name,
                        session.snapshot,
                        parse_digest(&session.projection.baseline.sha256)?,
                        stage_snapshot,
                        parse_digest(&operation.request.sha256)?,
                        &format!("{key}-backup"),
                        NOTEBOOK_SOURCE_MAX_BYTES,
                    )
                    .map_err(map_native)?,
            );
            Ok(())
        });
        let mut overwrite = match (acquired, overwrite) {
            (Ok(()), Some(overwrite)) => overwrite,
            (Err(error), _) => {
                let _ = marker.try_remove_owned();
                return self.finish_failure(key, operation, error);
            }
            _ => return self.finish_uncertain(key, operation),
        };
        let applied = run_overwrite(
            &mut overwrite,
            operation.stage.as_mut().ok_or(Failure::IoUnavailable)?,
            gate,
            || check_session_references(&registry, authority, session, now()?),
        );
        if let Err(error) = applied {
            let already_applied = overwrite
                .info()
                .is_ok_and(|info| info.phase == OverwritePhase::Applied);
            if !already_applied {
                session.invalid = true;
                if restore_if_needed(&mut overwrite).is_err() {
                    return self.finish_uncertain(key, operation);
                }
                operation.receipt.state = NotebookSourceSaveState::Failed;
                operation.receipt.failure = Some(error);
                if put_json(
                    &self.receipts,
                    &format!("{key}-terminal"),
                    &operation.receipt,
                )
                .is_err()
                {
                    return self.finish_uncertain(key, operation);
                }
                let _ = overwrite.retire_backup();
                drop(overwrite);
                let _ = marker.try_remove_owned();
                retire_stage(operation);
                return Ok(operation.receipt.clone());
            }
        }
        let next = match baseline(
            operation.request.byte_length,
            parse_digest(&operation.request.sha256)?,
        ) {
            Ok(next) => next,
            Err(_) => {
                session.invalid = true;
                return self.finish_uncertain(key, operation);
            }
        };
        operation.receipt.state = NotebookSourceSaveState::Saved;
        operation.receipt.failure = None;
        operation.receipt.baseline = Some(next.clone());
        operation.receipt.recovery_required = false;
        // The terminal receipt is durable before any original backup or pending
        // proof is retired. A failed journal keeps both and blocks new writers.
        if put_json(
            &self.receipts,
            &format!("{key}-terminal"),
            &operation.receipt,
        )
        .is_err()
        {
            session.invalid = true;
            return self.finish_uncertain(key, operation);
        }
        let _ = overwrite.retire_backup();
        drop(overwrite);
        // Reopen only to establish the *next* read baseline, never for writing.
        // A later external edit cannot turn a completed save into "not saved".
        match session
            .parent
            .open_file(&session.name, false)
            .map_err(map_native)
            .and_then(|mut reader| {
                let snapshot = reader.snapshot().map_err(map_native)?;
                if snapshot.identity != session.snapshot.identity
                    || snapshot.creation_time != session.snapshot.creation_time
                    || hex_digest(hash_file(&mut reader, snapshot)?) != operation.request.sha256
                {
                    return Err(Failure::SourceChanged);
                }
                Ok((reader, snapshot))
            }) {
            Ok((reader, snapshot)) => {
                session.reader = Some(reader);
                session.snapshot = snapshot;
                session.projection.baseline = next.clone();
                session.delivered_prefix = snapshot.length;
            }
            Err(_) => {
                session.invalid = true;
            }
        }
        let _ = marker.try_remove_owned();
        retire_stage(operation);
        Ok(operation.receipt.clone())
    }
    fn finish_failure(
        &self,
        key: &str,
        operation: &mut Operation,
        failure: Failure,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        operation.receipt.state = NotebookSourceSaveState::Failed;
        operation.receipt.failure = Some(failure);
        if put_json(
            &self.receipts,
            &format!("{key}-terminal"),
            &operation.receipt,
        )
        .is_err()
        {
            // The live receipt remains definite. Restart falls back to the
            // conservative durable commit record and never replays the effect.
            operation.receipt.recovery_required = true;
        }
        retire_stage(operation);
        Ok(operation.receipt.clone())
    }
    fn finish_uncertain(
        &self,
        key: &str,
        operation: &mut Operation,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        operation.receipt.state = NotebookSourceSaveState::EffectUncertain;
        operation.receipt.baseline = None;
        operation.receipt.failure = Some(Failure::IoUnavailable);
        operation.receipt.recovery_required = true;
        let _ = put_json(
            &self.receipts,
            &format!("{key}-terminal"),
            &operation.receipt,
        );
        Ok(operation.receipt.clone())
    }

    pub fn save_status(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceSaveStatusRequest,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let state = self.state()?;
        if let Some(operation) = state
            .operations
            .get(&operation_key(authority, &request.operation_id))
        {
            if operation.authority.file_scope != authority.file_scope
                || operation.authority.workspace_id != authority.workspace_id
                || operation.request.session_id != request.session_id
            {
                return Err(Failure::PermissionDenied);
            }
            return Ok(operation.receipt.clone());
        }
        self.persisted_status(authority, request)
    }
    fn persisted_status(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceSaveStatusRequest,
    ) -> Result<NotebookSourceSaveReceipt, Failure> {
        let key = operation_key(authority, &request.operation_id);
        let journal = read_json::<BeginJournal>(&self.receipts, &format!("{key}-begin"))?
            .ok_or(Failure::NotFound)?;
        if journal.request.session_id != request.session_id
            || journal.request.operation_id != request.operation_id
        {
            return Err(Failure::OperationConflict);
        }
        let terminal =
            read_json::<NotebookSourceSaveReceipt>(&self.receipts, &format!("{key}-terminal"));
        let terminal_unreadable = terminal.is_err();
        if let Ok(Some(receipt)) = terminal {
            if receipt.session_id != request.session_id
                || receipt.operation_id != request.operation_id
            {
                return Err(Failure::IntegrityMismatch);
            }
            return Ok(receipt);
        }
        let committing = match read_json::<NotebookSourceSaveReceipt>(
            &self.receipts,
            &format!("{key}-commit"),
        ) {
            Ok(Some(_)) => true,
            Ok(None) => terminal_unreadable,
            Err(_) => true,
        };
        Ok(NotebookSourceSaveReceipt {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            state: if committing {
                NotebookSourceSaveState::EffectUncertain
            } else {
                NotebookSourceSaveState::Cancelled
            },
            accepted_bytes: if committing {
                journal.request.byte_length
            } else {
                0
            },
            byte_length: journal.request.byte_length,
            baseline: None,
            failure: if committing {
                Some(Failure::IoUnavailable)
            } else {
                None
            },
            recovery_required: committing,
        })
    }
    pub fn close(
        &self,
        authority: &SourceSessionAuthority,
        request: &NotebookSourceCloseRequest,
    ) -> Result<NotebookSourceCloseResult, Failure> {
        request.validate().map_err(|_| Failure::InvalidRequest)?;
        let mut state = self.state()?;
        let Some(session) = state.sessions.get_mut(&request.session_id) else {
            return Ok(NotebookSourceCloseResult {
                session_id: request.session_id.clone(),
                closed: true,
            });
        };
        if session.authority != *authority {
            return Err(Failure::PermissionDenied);
        }
        session.reader = None;
        session.closed = true;
        for (key, operation) in &mut state.operations {
            if operation.request.session_id == request.session_id
                && operation.receipt.state == NotebookSourceSaveState::Staging
            {
                operation.receipt.state = NotebookSourceSaveState::Cancelled;
                put_json(
                    &self.receipts,
                    &format!("{key}-terminal"),
                    &operation.receipt,
                )?;
                retire_stage(operation);
            }
        }
        state.sessions.remove(&request.session_id);
        Ok(NotebookSourceCloseResult {
            session_id: request.session_id.clone(),
            closed: true,
        })
    }
}

fn session_mut<'a>(
    state: &'a mut State,
    authority: &SourceSessionAuthority,
    id: &str,
) -> Result<&'a mut Session, Failure> {
    let session = state.sessions.get_mut(id).ok_or(Failure::NotFound)?;
    if session.authority != *authority {
        return Err(Failure::PermissionDenied);
    }
    if session.closed {
        return Err(Failure::SessionClosed);
    }
    if session.invalid {
        return Err(Failure::SourceChanged);
    }
    Ok(session)
}
fn check_operation(
    operation: &Operation,
    authority: &SourceSessionAuthority,
    session: &str,
) -> Result<(), Failure> {
    if operation.authority != *authority || operation.request.session_id != session {
        return Err(Failure::PermissionDenied);
    }
    Ok(())
}
fn check_reference<'a>(
    state: &'a crate::RegistryState,
    authority: &SourceSessionAuthority,
    id: &str,
    capability: FileReferenceCapability,
    now: u64,
) -> Result<(&'a crate::AllowedRootRecord, &'a crate::FileReferenceRecord), Failure> {
    let reference = state.references.get(id).ok_or(Failure::NotFound)?;
    let root = state
        .roots
        .get(&reference.root_id)
        .ok_or(Failure::NotFound)?;
    if reference.scope != authority.file_scope || root.scope != authority.file_scope {
        return Err(Failure::PermissionDenied);
    }
    if reference
        .expires_at_unix_ms
        .is_some_and(|expiry| expiry <= now)
    {
        return Err(Failure::ReferenceExpired);
    }
    if reference.prospective
        || reference.kind != FileReferenceKind::File
        || !reference.capabilities.contains(&capability)
        || (capability == FileReferenceCapability::Write
            && root.access != crate::AllowedRootAccess::ReadWrite)
    {
        return Err(Failure::PermissionDenied);
    }
    Ok((root, reference))
}
fn open_reference(
    state: &crate::RegistryState,
    authority: &SourceSessionAuthority,
    id: &str,
    capability: FileReferenceCapability,
    now: u64,
) -> Result<(NativeDirectory, OsString, NativeFile), Failure> {
    let (root, reference) = check_reference(state, authority, id, capability, now)?;
    let mut parent = NativeDirectory::open_trusted(&root.path).map_err(map_native)?;
    let mut components = reference.relative_path.components().peekable();
    let mut name = None;
    while let Some(component) = components.next() {
        let std::path::Component::Normal(component) = component else {
            return Err(Failure::PermissionDenied);
        };
        if components.peek().is_some() {
            parent = parent.open_directory(component).map_err(map_native)?;
        } else {
            name = Some(component.to_owned());
        }
    }
    let name = name.ok_or(Failure::PermissionDenied)?;
    let file = parent.open_file(&name, false).map_err(map_native)?;
    Ok((parent, name, file))
}
fn check_session_references(
    state: &crate::RegistryState,
    authority: &SourceSessionAuthority,
    session: &Session,
    now: u64,
) -> Result<(), Failure> {
    check_reference(
        state,
        authority,
        &session.read_reference,
        FileReferenceCapability::Read,
        now,
    )?;
    check_reference(
        state,
        authority,
        session
            .write_reference
            .as_deref()
            .ok_or(Failure::PermissionDenied)?,
        FileReferenceCapability::Write,
        now,
    )?;
    Ok(())
}
fn verify_write_target(
    state: &crate::RegistryState,
    authority: &SourceSessionAuthority,
    session: &Session,
    now: u64,
) -> Result<(), Failure> {
    let (parent, name, file) = open_reference(
        state,
        authority,
        session
            .write_reference
            .as_deref()
            .ok_or(Failure::PermissionDenied)?,
        FileReferenceCapability::Write,
        now,
    )?;
    if file.snapshot().map_err(map_native)? != session.snapshot
        || parent.snapshot().map_err(map_native)?.identity
            != session.parent.snapshot().map_err(map_native)?.identity
        || !yichen_file_native::equivalent_existing_names(&wide(&name), &wide(&session.name))
            .map_err(map_native)?
    {
        return Err(Failure::SourceChanged);
    }
    Ok(())
}
fn run_overwrite(
    overwrite: &mut NativeOverwrite,
    stage: &mut NativeFile,
    gate: &mut impl SourceCommitGate,
    mut permission: impl FnMut() -> Result<(), Failure>,
) -> Result<(), Failure> {
    loop {
        let phase = overwrite.info().map_err(map_native)?.phase;
        let step = match phase {
            OverwritePhase::BackupCopy => OverwriteStep::BackupCopy,
            OverwritePhase::BackupSync => OverwriteStep::BackupSync,
            OverwritePhase::BackupVerify => OverwriteStep::BackupVerify,
            OverwritePhase::Ready | OverwritePhase::Write => OverwriteStep::Write,
            OverwritePhase::Eof => OverwriteStep::Eof,
            OverwritePhase::Sync => OverwriteStep::Sync,
            OverwritePhase::Verify => OverwriteStep::Verify,
            OverwritePhase::Applied => return Ok(()),
            _ => return Err(Failure::IoUnavailable),
        };
        gate.run(&mut || {
            permission()?;
            overwrite
                .step(step, Some(stage))
                .map_err(map_native)
                .map(|_| ())
        })?;
    }
}
fn restore_if_needed(overwrite: &mut NativeOverwrite) -> Result<(), Failure> {
    let info = overwrite.info().map_err(map_native)?;
    if !info.write_started {
        return Ok(());
    }
    if !matches!(
        info.phase,
        OverwritePhase::RestoreCopy
            | OverwritePhase::RestoreEof
            | OverwritePhase::RestoreSync
            | OverwritePhase::RestoreVerify
    ) {
        overwrite
            .step(OverwriteStep::StartRestore, None)
            .map_err(map_native)?;
    }
    loop {
        let step = match overwrite.info().map_err(map_native)?.phase {
            OverwritePhase::RestoreCopy => OverwriteStep::RestoreCopy,
            OverwritePhase::RestoreEof => OverwriteStep::RestoreEof,
            OverwritePhase::RestoreSync => OverwriteStep::RestoreSync,
            OverwritePhase::RestoreVerify => OverwriteStep::RestoreVerify,
            OverwritePhase::Restored => return Ok(()),
            _ => return Err(Failure::IoUnavailable),
        };
        overwrite.step(step, None).map_err(map_native)?;
    }
}
fn private_directory(
    parent: &NativeDirectory,
    name: &str,
) -> Result<NativePrivateDirectory, Failure> {
    match parent.create_private_directory(name) {
        Ok(directory) => Ok(directory),
        Err(NativeError::Conflict) => {
            let snapshot = parent.metadata(OsStr::new(name)).map_err(map_native)?;
            parent
                .open_private_directory(OsStr::new(name), snapshot.identity)
                .map_err(map_native)
        }
        Err(error) => Err(map_native(error)),
    }
}
fn source_has_pending_effect(parent: &NativeDirectory, snapshot: ObjectSnapshot) -> bool {
    let name = format!(".yichen-notebook-source-{}", source_key(snapshot));
    let directory = match parent.metadata(OsStr::new(&name)) {
        Err(NativeError::NotFound) => return false,
        Ok(metadata) => match parent.open_private_directory(OsStr::new(&name), metadata.identity) {
            Ok(directory) => directory,
            Err(_) => return true,
        },
        Err(_) => return true,
    };
    !matches!(
        read_json::<serde_json::Value>(&directory, "pending"),
        Ok(None)
    )
}
fn create_json<T: Serialize>(
    directory: &NativePrivateDirectory,
    name: &str,
    value: &T,
) -> Result<PrivateStagingFile, Failure> {
    let bytes = serde_json::to_vec(value).map_err(|_| Failure::IntegrityMismatch)?;
    if bytes.len() > MAX_JOURNAL_BYTES as usize {
        return Err(Failure::LimitExceeded);
    }
    let mut file = directory
        .create_private_staging(name, u64::from(MAX_JOURNAL_BYTES))
        .map_err(map_native)?;
    file.write_all(&bytes).map_err(|_| Failure::IoUnavailable)?;
    file.sync().map_err(map_native)?;
    Ok(file)
}
fn put_json<T: Serialize>(
    directory: &NativePrivateDirectory,
    name: &str,
    value: &T,
) -> Result<(), Failure> {
    let file = create_json(directory, name, value)?;
    drop(file);
    Ok(())
}
fn read_json<T: for<'de> Deserialize<'de>>(
    directory: &NativePrivateDirectory,
    name: &str,
) -> Result<Option<T>, Failure> {
    let mut file = match directory.open_staging(OsStr::new(name)) {
        Ok(file) => file,
        Err(NativeError::NotFound) => return Ok(None),
        Err(error) => return Err(map_native(error)),
    };
    let snapshot = file.snapshot().map_err(map_native)?;
    if snapshot.length > u64::from(MAX_JOURNAL_BYTES) {
        return Err(Failure::IntegrityMismatch);
    }
    directory
        .qualify_live_owned_staging(
            OsStr::new(name),
            &file,
            snapshot,
            u64::from(MAX_JOURNAL_BYTES),
        )
        .map_err(map_native)?;
    let bytes = file
        .read_range(snapshot, 0, snapshot.length as u32)
        .map_err(map_native)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Failure::IntegrityMismatch)
}
fn retire_stage(operation: &mut Operation) {
    if let Some(file) = operation.stage.take() {
        if let Ok(snapshot) = file.snapshot() {
            if let Ok(stage) = operation.private.consume_live_owned_staging(
                OsStr::new(&format!(
                    "{}-stage",
                    operation_key(&operation.authority, &operation.request.operation_id)
                )),
                file,
                snapshot,
                NOTEBOOK_SOURCE_MAX_BYTES,
            ) {
                let mut stage = stage;
                let _ = stage.remove_owned();
                return;
            }
        }
    }
}
fn hash_file(file: &mut NativeFile, snapshot: ObjectSnapshot) -> Result<[u8; 32], Failure> {
    check_size(snapshot.length)?;
    let mut offset = 0;
    let mut digest = Sha256::new();
    while offset < snapshot.length {
        let count =
            (snapshot.length - offset).min(u64::from(NOTEBOOK_SOURCE_CHUNK_MAX_BYTES)) as u32;
        let bytes = file
            .read_range(snapshot, offset, count)
            .map_err(map_native)?;
        digest.update(&bytes);
        offset += u64::from(count);
    }
    if file.snapshot().map_err(map_native)? != snapshot {
        return Err(Failure::SourceChanged);
    }
    Ok(digest.finalize().into())
}
fn baseline(length: u64, digest: [u8; 32]) -> Result<NotebookSourceBaseline, Failure> {
    Ok(NotebookSourceBaseline {
        version_id: random_id("source-version")?,
        byte_length: length,
        sha256: hex_digest(digest),
    })
}
fn random_id(prefix: &str) -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| Failure::IoUnavailable)?;
    Ok(format!(
        "{prefix}-{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}
fn operation_key(authority: &SourceSessionAuthority, operation: &str) -> String {
    let mut digest = Sha256::new();
    for part in [
        authority.file_scope.person_id(),
        authority.workspace_id.as_str(),
        authority.file_scope.workspace_id().unwrap_or(""),
        operation,
    ] {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    hex_digest(digest.finalize().into())
}
fn source_key(snapshot: ObjectSnapshot) -> String {
    let mut digest = Sha256::new();
    match snapshot.identity {
        WindowsFileIdentity::WindowsFileId128 { volume, file_id } => {
            digest.update([1]);
            digest.update(volume.to_le_bytes());
            digest.update(file_id);
        }
        WindowsFileIdentity::WindowsFileIndex64 { volume, file_index } => {
            digest.update([2]);
            digest.update(volume.to_le_bytes());
            digest.update(file_index.to_le_bytes());
        }
    }
    digest.update(snapshot.creation_time.to_le_bytes());
    hex_digest(digest.finalize().into())
}
fn parse_digest(value: &str) -> Result<[u8; 32], Failure> {
    if value.len() != 64 {
        return Err(Failure::IntegrityMismatch);
    }
    let mut bytes = [0u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(Failure::IntegrityMismatch),
        };
        bytes[index] = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Ok(bytes)
}
fn hex_digest(value: [u8; 32]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn check_size(length: u64) -> Result<(), Failure> {
    if length > NOTEBOOK_SOURCE_MAX_BYTES {
        Err(Failure::LimitExceeded)
    } else {
        Ok(())
    }
}
fn now() -> Result<u64, Failure> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::IoUnavailable)?
        .as_millis()
        .try_into()
        .map_err(|_| Failure::IoUnavailable)
}
fn wide(name: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    name.encode_wide().collect()
}
fn map_native(error: NativeError) -> Failure {
    match error {
        NativeError::VersionConflict | NativeError::Conflict => Failure::SourceChanged,
        NativeError::AccessDenied => Failure::PermissionDenied,
        NativeError::NotFound => Failure::NotFound,
        NativeError::LimitExceeded => Failure::LimitExceeded,
        NativeError::UnsafeObject
        | NativeError::UnsupportedIdentityProfile
        | NativeError::SourceUnsupported => Failure::WriteProtectionUnavailable,
        NativeError::InvalidName => Failure::InvalidRequest,
        NativeError::Unavailable
        | NativeError::SourceUnavailable
        | NativeError::EffectUncertain => Failure::IoUnavailable,
    }
}
fn map_file(error: crate::FileError) -> Failure {
    match error.kind() {
        crate::FileErrorKind::ReferenceExpired => Failure::ReferenceExpired,
        crate::FileErrorKind::ReferenceNotFound | crate::FileErrorKind::RootNotFound => {
            Failure::NotFound
        }
        crate::FileErrorKind::ScopeMismatch | crate::FileErrorKind::AccessDenied => {
            Failure::PermissionDenied
        }
        _ => Failure::IoUnavailable,
    }
}
