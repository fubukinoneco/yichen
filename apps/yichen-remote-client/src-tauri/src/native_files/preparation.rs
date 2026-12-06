use std::{ffi::OsStr, path::Path, sync::Arc};

use sha2::{Digest, Sha256};
use yichen_contracts::{AuthenticatedTransferContext, TransferActor, TransferEnqueueRequest, TransferObjectRef,
    TransferReceiverIntent, UnifiedTransferDescriptor};
use yichen_transfer::core::{AuthorizationGuard, CoreError};

use super::{journal::RecordError, maintenance::{MaintenanceRecovery, State, StateFile}, picker::HeldDestination, record::{ReceiverRecord, ResumeOwner}, recovery::{DestinationPurpose, Event, Preparation, Recovery, Selection},
    sink::HeldReceiver, receiver_expectation::PublishedSourceExpectation,
    platform::{NativeError, NativeFiles, OperationLease, RemoteDirectory, RemoteFile, RemoteOwnedStaging, WorkerRecord,
        consume_live_owned, decode_path, encode_path, entity, open_private, require_cold_entity, validate_new_name}};

pub(super) struct ReceiverRequest<'a> {
    pub source_id: &'a str,
    pub actor: &'a TransferActor,
    pub storage_owner: &'a str,
    pub operation_id: &'a str,
    pub source: Option<&'a TransferObjectRef>,
    pub published_source: Option<&'a PublishedSourceExpectation>,
    pub total_bytes: Option<u64>,
    pub expected_sha256: Option<&'a str>,
}

impl ReceiverRequest<'_> {
    fn validate(&self) -> Result<(), CoreError> {
        self.actor.validate().map_err(|_| CoreError::InvalidContract)?;
        let maximum = match (self.source, self.published_source, self.total_bytes) {
            (Some(source), None, Some(total_bytes)) => {
                source.validate().map_err(|_| CoreError::InvalidContract)?;
                if !matches!(source.domain.as_str(), "system.local_file_manager" | "pixel.appearance")
                    || (source.domain == "pixel.appearance" && (self.expected_sha256 != Some(source.version.as_str())
                        || source.binding_generation != 1)) { return Err(CoreError::InvalidContract); }
                total_bytes
            }
            (None, Some(expected), total_bytes) => {
                expected.validate()?;
                if total_bytes.is_some_and(|bytes| bytes != expected.max_bytes()) || self.expected_sha256.is_some() {
                    return Err(CoreError::InvalidContract);
                }
                expected.max_bytes()
            }
            _ => return Err(CoreError::InvalidContract),
        };
        if self.expected_sha256.is_some_and(|sha| sha.len() != 64 || !sha.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) { return Err(CoreError::InvalidContract); }
        yichen_transfer::select_new_transfer_chunk_bytes(maximum, Default::default()).map(|_| ())
    }
}

pub(super) struct PreparedReceiver {
    record: ReceiverRecord<WorkerRecord>,
    parent: RemoteDirectory,
    stage: Option<RemoteFile>,
    operation: OperationLease,
    maintenance: MaintenanceRecovery<WorkerRecord>,
    missing_removal: Option<RemoteOwnedStaging>,
    missing_io_unknown: bool,
}

impl PreparedReceiver {
    pub(super) fn preparation(&self) -> &Preparation {
        // Construction requires the durable Prepared frame before publication.
        self.record.facts().preparation.as_ref().expect("prepared receiver invariant")
    }

    pub(super) fn facts(&self) -> &Recovery { self.record.facts() }

    pub(super) fn automatic_body_suppressed(&self, session_sha256: &str) -> bool {
        match &self.maintenance {
            MaintenanceRecovery::Known(file) => file.state().auto_resume_failed_session_sha256.as_deref() == Some(session_sha256),
            MaintenanceRecovery::ExplicitResumeRequired => true,
        }
    }

    pub(super) fn requires_explicit_resume(&self) -> bool {
        match &self.maintenance { MaintenanceRecovery::Known(file) => file.state().paused,
            MaintenanceRecovery::ExplicitResumeRequired => true }
    }

    /// Retain the exact first request before network dispatch. A missing first
    /// acknowledgement may repeat this request, never mint another operation.
    pub(super) fn enqueue_intent(&mut self, request: TransferEnqueueRequest) -> Result<(), CoreError> {
        if let Some(original) = &self.record.facts().enqueue_request {
            return if original == &request { Ok(()) } else { Err(CoreError::Conflict) };
        }
        self.record.append(Event::EnqueueIntent { request }).map_err(record_error)
    }

    pub(super) fn bind(mut self, descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<HeldReceiver, CoreError> {
        let fingerprint = self.facts().userdata_prepared_fingerprint.clone();
        self.bind_with_fingerprint(descriptor, context, fingerprint, guard)
    }

    pub(super) fn bind_with_fingerprint(mut self, descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext,
        userdata_prepared_fingerprint: Option<String>, guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<HeldReceiver, CoreError> {
        if self.record.facts().enqueue_request.is_none() { return Err(CoreError::InvalidState); }
        if let Some(original) = &self.record.facts().descriptor {
            if original != &descriptor || context.source_id != self.preparation().source_id
                || context.actor != self.preparation().actor
                || self.facts().userdata_prepared_fingerprint != userdata_prepared_fingerprint { return Err(CoreError::Conflict); }
        } else {
            self.record.append(Event::Bound { descriptor, context: context.clone(), userdata_prepared_fingerprint }).map_err(record_error)?;
        }
        Ok(HeldReceiver::new(self.record, self.parent, self.stage, context, guard,
            self.operation, self.maintenance))
    }

    /// An authenticated Missing terminates this original read. The passive
    /// record only permits removal of its empty, continuously held stage.
    pub(super) fn observe_userdata_missing(&mut self, request_fingerprint: &str,
        current: impl Fn() -> Result<(), CoreError>) -> Result<(), CoreError> {
        current()?;
        if self.missing_io_unknown { return Err(CoreError::EffectUncertain); }
        let original = self.facts().userdata_missing.as_deref();
        if original.is_some_and(|fp| fp != request_fingerprint) { return Err(CoreError::Conflict); }
        if entity(self.parent.snapshot().map_err(native_error)?).map_err(native_error)? != self.preparation().selection.parent {
            return Err(CoreError::Conflict);
        }
        let snapshot = self.stage.as_ref().map(|stage| stage.snapshot().map_err(native_error)).transpose()?;
        if let Some(snapshot) = snapshot {
            if snapshot.directory || snapshot.length != 0
                || entity(snapshot).map_err(native_error)? != self.preparation().selection.staging { return Err(CoreError::Conflict); }
        } else if original.is_none() { return Err(CoreError::EffectUncertain); }
        if original.is_none() {
            self.record.append(Event::UserDataMissing { request_fingerprint: request_fingerprint.into() }).map_err(record_error)?;
        }
        current()?;
        if let Some(snapshot) = snapshot {
            if self.stage.as_ref().ok_or(CoreError::InvalidState)?.snapshot().map_err(native_error)? != snapshot { return Err(CoreError::Conflict); }
            let selected = &self.preparation().selection;
            let private = open_private(&self.parent, OsStr::new(&selected.private_directory_name),
                &selected.private_directory, false).map_err(native_error)?;
            let name = selected.staging_name.clone();
            current()?;
            self.missing_io_unknown = true;
            let stage = self.stage.take().ok_or(CoreError::EffectUncertain)?;
            let owned = consume_live_owned(&private, OsStr::new(&name), stage,
                snapshot, 0).map_err(|_| CoreError::EffectUncertain)?;
            self.missing_removal = Some(owned);
            current().map_err(|_| CoreError::EffectUncertain)?;
            self.missing_removal.as_mut().ok_or(CoreError::InvalidState)?.remove_owned().map_err(|_| CoreError::EffectUncertain)?;
            current().map_err(|_| CoreError::EffectUncertain)?;
            self.missing_removal = None;
            self.missing_io_unknown = false;
        }
        Ok(())
    }
}

/// Selection comes only from a native picker or native recovery locator. No
/// renderer or server path is accepted by the shell at this boundary.
pub(super) fn prepare(native: &NativeFiles, request: ReceiverRequest<'_>, selected: &Path) -> Result<PreparedReceiver, CoreError> {
    let directory_path = selected.parent().ok_or(CoreError::InvalidContract)?;
    let name = selected.file_name().and_then(OsStr::to_str).ok_or(CoreError::InvalidContract)?;
    validate_new_name(name).map_err(native_error)?;
    let parent = native.open_selected_directory(directory_path).map_err(native_error)?;
    let parent_entity = entity(parent.snapshot().map_err(native_error)?).map_err(native_error)?;
    prepare_held(native, request, HeldDestination { parent, parent_entity, parent_path: directory_path.to_owned(),
        file_name: name.into(), purpose: DestinationPurpose::UserSelected })
}

/// Consume the picker-held entity rather than reopening a pathname after user
/// confirmation. Private cache destinations are minted by the native factory.
pub(super) fn prepare_held(native: &NativeFiles, request: ReceiverRequest<'_>, destination: HeldDestination)
    -> Result<PreparedReceiver, CoreError> {
    destination.verify().map_err(native_error)?;
    let HeldDestination { parent, parent_entity, parent_path, file_name: name, purpose } = destination;
    validate_new_name(&name).map_err(native_error)?;
    let device = match request.actor {
        TransferActor::ServerMember { device_id, .. } => device_id,
        _ => return Err(CoreError::InvalidContract),
    };
    let record_id = record_locator(&request)?;
    request.validate()?;
    yichen_contracts::UnifiedTransferIdentity { protocol_version: 1, source_id: request.source_id.into(),
        transfer_id: record_id.clone(), idempotency_key: request.operation_id.into() }
        .validate().map_err(|_| CoreError::InvalidContract)?;
    if let DestinationPurpose::PrivateAppearanceCache { cache_object_id } = &purpose {
        if request.source.is_none_or(|source| source.domain != "pixel.appearance") || name != format!("{cache_object_id}.body") {
            return Err(CoreError::InvalidContract);
        }
        let (actual, _private, fixed_path) = native.cache_parent(request.storage_owner, false).map_err(native_error)?;
        if entity(actual.snapshot().map_err(native_error)?).map_err(native_error)? != parent_entity
            || fixed_path != parent_path { return Err(CoreError::Conflict); }
    }
    if let DestinationPurpose::PrivateMediaResult { result_id, entry_ref, expected_revision, .. } = &purpose {
        if !matches!(request.published_source, Some(PublishedSourceExpectation::File {
            entry_ref: original_entry, expected_revision: original_revision, total_bytes })
            if original_entry == entry_ref && original_revision == expected_revision
                && request.total_bytes == Some(*total_bytes))
            || name != format!("{result_id}.body") { return Err(CoreError::InvalidContract); }
        let (actual, _private, fixed_path) = native.cache_parent(request.storage_owner, false).map_err(native_error)?;
        if entity(actual.snapshot().map_err(native_error)?).map_err(native_error)? != parent_entity
            || fixed_path != parent_path { return Err(CoreError::Conflict); }
    }
    if let DestinationPurpose::PrivateUserDataResult { result_id, component_id, relative_path, operation } = &purpose {
        if request.published_source.is_none_or(|expected|
            !expected.matches_userdata_purpose(component_id, relative_path, *operation))
            || name != format!("{result_id}.body") { return Err(CoreError::InvalidContract); }
        let (actual, _private, fixed_path) = native.userdata_parent(request.storage_owner, false).map_err(native_error)?;
        if entity(actual.snapshot().map_err(native_error)?).map_err(native_error)? != parent_entity
            || fixed_path != parent_path { return Err(CoreError::Conflict); }
    }
    let locator = encode_path(&parent_path).map_err(native_error)?;
    let encoded_path = serde_json::to_vec(&locator).map_err(|_| CoreError::InvalidContract)?;
    if encoded_path.len() > super::journal::MAX_PAYLOAD - 8192 { return Err(CoreError::LimitExceeded); }
    let operation = native.admit_operation(&record_id).map_err(native_error)?;

    // Original operation lookup always precedes creating any selected staging.
    match native.reopen_record(&record_id) {
        Ok(storage) => {
            let record = ReceiverRecord::recover(storage, ResumeOwner { record_id: &record_id,
                source_id: request.source_id, actor: request.actor, storage_owner: request.storage_owner }).map_err(record_error)?;
            return restore_held(native, request, record, HeldDestination { parent, parent_entity, parent_path,
                file_name: name, purpose }, operation);
        }
        Err(NativeError::NotFound) => {}
        Err(error) => return Err(native_error(error)),
    }

    match parent.open_file(OsStr::new(&name), false) {
        Err(NativeError::NotFound) => {},
        Ok(_) => return Err(CoreError::Conflict),
        Err(error) => return Err(native_error(error)),
    }

    let stage_id = yichen_interconnect::client::random_hex::<32>().map_err(|_| CoreError::StorageUnavailable)?;
    let private_name = format!("yichen-receive-{stage_id}");
    let private = parent.create_private_directory(&private_name).map_err(native_error)?;
    let stage = private.create_staging("content.bin").map_err(native_error)?;
    let staging = entity(stage.snapshot().map_err(native_error)?).map_err(native_error)?;
    let version: String = Sha256::digest(serde_json::to_vec(&staging).map_err(|_| CoreError::StorageUnavailable)?)
        .iter().map(|byte| format!("{byte:02x}")).collect();
    let preparation = Preparation { record_id: record_id.clone(), operation_id: request.operation_id.into(),
        source_id: request.source_id.into(), actor: request.actor.clone(), source: request.source.cloned(),
        published_source: request.published_source.cloned(), total_bytes: request.total_bytes,
        expected_sha256: request.expected_sha256.map(str::to_owned), purpose,
        receiver: TransferReceiverIntent { preparation_id: stage_id.clone(), device_id: device.clone(), storage_owner: request.storage_owner.into(),
            destination: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: stage_id,
                version, binding_generation: 1 } },
        selection: Selection { parent_path_native: locator, parent: parent_entity,
            file_name: name.into(), private_directory_name: private_name,
            private_directory: entity(private.snapshot().map_err(native_error)?).map_err(native_error)?,
            staging_name: "content.bin".into(), staging },
    };
    let record = ReceiverRecord::create(native.create_record(&record_id).map_err(native_error)?, preparation).map_err(record_error)?;
    let maintenance = MaintenanceRecovery::Known(StateFile::create(native.create_state(&record_id).map_err(native_error)?,
        State { record_id, paused: false, disconnected_since: None,
            auto_resume_failed_session_sha256: None }).map_err(record_error)?);
    Ok(PreparedReceiver { record, parent, stage: Some(stage), operation, maintenance,
        missing_removal: None, missing_io_unknown: false })
}

/// Bootstrap only the deterministic original native record. Missing records
/// are uncertain, never permission for another CREATE or a new picker target.
pub(super) fn resume_original(native: &NativeFiles, request: ReceiverRequest<'_>) -> Result<PreparedReceiver, CoreError> {
    resume_original_if_present(native, request)?.ok_or(CoreError::EffectUncertain)
}

pub(super) fn resume_original_if_present(native: &NativeFiles, request: ReceiverRequest<'_>)
    -> Result<Option<PreparedReceiver>, CoreError> {
    let record_id = record_locator(&request)?;
    let operation = native.admit_operation(&record_id).map_err(native_error)?;
    let storage = match native.reopen_record(&record_id) {
        Ok(storage) => storage,
        Err(NativeError::NotFound) => return Ok(None),
        Err(error) => return Err(native_error(error)),
    };
    let record = ReceiverRecord::recover(storage,
        ResumeOwner { record_id: &record_id, source_id: request.source_id, actor: request.actor,
            storage_owner: request.storage_owner }).map_err(record_error)?;
    let prepared = record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
    require_cold_entity(&prepared.selection.parent).map_err(native_error)?;
    require_cold_entity(&prepared.selection.private_directory).map_err(native_error)?;
    require_cold_entity(&prepared.selection.staging).map_err(native_error)?;
    let (parent, parent_path) = match &prepared.purpose {
        DestinationPurpose::UserSelected => {
            let path = decode_path(&prepared.selection.parent_path_native).map_err(native_error)?;
            (native.open_selected_directory(&path).map_err(native_error)?, path)
        }
        DestinationPurpose::PrivateAppearanceCache { .. } => {
            let (parent, _private, path) = native.cache_parent(request.storage_owner, false).map_err(native_error)?;
            (parent, path)
        }
        DestinationPurpose::PrivateMediaResult { .. } => {
            let (parent, _private, path) = native.cache_parent(request.storage_owner, false).map_err(native_error)?;
            (parent, path)
        }
        DestinationPurpose::PrivateUserDataResult { .. } => {
            let (parent, _private, path) = native.userdata_parent(request.storage_owner, false).map_err(native_error)?;
            (parent, path)
        }
    };
    let destination = HeldDestination { parent_entity: entity(parent.snapshot().map_err(native_error)?).map_err(native_error)?,
        parent, parent_path, file_name: prepared.selection.file_name.clone(), purpose: prepared.purpose.clone() };
    restore_held(native, request, record, destination, operation).map(Some)
}

fn restore_held(native: &NativeFiles, request: ReceiverRequest<'_>, record: ReceiverRecord<WorkerRecord>,
    destination: HeldDestination, operation: OperationLease) -> Result<PreparedReceiver, CoreError> {
    destination.verify().map_err(native_error)?;
    let prepared = record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
    // A reopened record has no original fd proof, even in the same process.
    require_cold_entity(&prepared.selection.parent).map_err(native_error)?;
    require_cold_entity(&prepared.selection.private_directory).map_err(native_error)?;
    require_cold_entity(&prepared.selection.staging).map_err(native_error)?;
    if prepared.operation_id != request.operation_id
        || request.source.is_some_and(|source| prepared.source.as_ref() != Some(source))
        || prepared.published_source.as_ref() != request.published_source
        || request.total_bytes.is_some_and(|bytes| prepared.total_bytes != Some(bytes))
        || (request.published_source.is_none() && prepared.expected_sha256.as_deref() != request.expected_sha256)
        || prepared.purpose != destination.purpose || prepared.selection.parent != destination.parent_entity
        || prepared.selection.file_name != destination.file_name { return Err(CoreError::Conflict); }
    if record.facts().retirement_dispatched || record.facts().retired { return Err(CoreError::InvalidState); }
    let stage = if record.facts().dispatched { None } else {
        let expected = &prepared.selection.private_directory;
        let directory = open_private(&destination.parent, OsStr::new(&prepared.selection.private_directory_name),
            expected, true).map_err(native_error)?;
        match directory.open_staging(OsStr::new(&prepared.selection.staging_name)) {
            Ok(stage) => {
                if entity(stage.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.staging { return Err(CoreError::Conflict); }
                Some(stage)
            }
            Err(NativeError::NotFound) if record.facts().userdata_missing.is_some() => None,
            Err(error) => return Err(native_error(error)),
        }
    };
    let maintenance = match native.reopen_state(&prepared.record_id) {
        Ok(storage) => StateFile::load_or_pause(storage, &prepared.record_id).map_err(record_error)?,
        Err(NativeError::NotFound) => MaintenanceRecovery::ExplicitResumeRequired,
        Err(error) => return Err(native_error(error)),
    };
    Ok(PreparedReceiver { record, parent: destination.parent, stage, operation, maintenance,
        missing_removal: None, missing_io_unknown: false })
}

fn record_locator(request: &ReceiverRequest<'_>) -> Result<String, CoreError> {
    request.validate()?;
    let locator = serde_json::to_vec(&("yichen.remote-client.receiver-locator.v1", request.source_id,
        request.actor, request.storage_owner, request.operation_id)).map_err(|_| CoreError::InvalidContract)?;
    Ok(format!("{:x}", Sha256::digest(locator)))
}

fn record_error(error: RecordError) -> CoreError {
    match error { RecordError::Limited => CoreError::LimitExceeded, RecordError::Invalid => CoreError::InvalidContract,
        RecordError::Quarantined | RecordError::Unavailable => CoreError::EffectUncertain }
}
fn native_error(error: NativeError) -> CoreError {
    match error { NativeError::Conflict | NativeError::VersionConflict => CoreError::Conflict,
        NativeError::LimitExceeded => CoreError::LimitExceeded, NativeError::EffectUncertain => CoreError::EffectUncertain,
        _ => CoreError::StorageUnavailable }
}
