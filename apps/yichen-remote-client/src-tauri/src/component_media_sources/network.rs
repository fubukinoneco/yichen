//! A FileDownload consumer in the original native receiver namespace. This is
//! not the resource provider's NetworkStreamToken or a second transfer owner.
//! This is download-then-open, not streaming Preview or a reusable media cache.
use std::{
    ffi::OsStr,
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LocalFileEntryKind, LocalFileEntryView, LocalFileListRequest, MediaSourceKind,
    RemoteAuthenticatedSession, ServerFileAction, TransferActor, TransferCommitReceipt, TransferEnqueueRequest,
    TransferResourceRequest, UnifiedTransferDescriptor, WorkspaceTransferDownloadRequest, LOCAL_FILE_REMOTE_PAGE_MAX,
};
use yichen_interconnect::client::ClientError;
use yichen_transfer::core::{CoreError, CoreLimits};

use crate::{
    RemoteClient, component_projection::PortLease,
    local_files::{LocalFilesRead, LocalFilesResult},
    state::{Core, NativeWork, Scope},
};
use super::{
    client_picker::choice_scope,
    completed::{CompletedBody, CompletedExpectation, read_verified_range},
    download_driver::{DownloadCompletion, DownloadDriver, core_error},
    picker::HeldDestination,
    platform::{NativeError, NativeFileConfig, NativeFiles, ObjectSnapshot, OperationLease,
        RemoteDirectory, RemoteFile, RemoteOwnedStaging, RemotePrivateDirectory, WorkerRecord,
        consume_live_owned, entity},
    preparation::{ReceiverRequest, prepare_held, resume_original_if_present},
    receiver_expectation::PublishedSourceExpectation,
    record::{ReceiverRecord, ResumeOwner},
    recovery::{DestinationPurpose, Preparation},
    sink::snapshot_revision,
};

/// Only opaque Host metadata locators enter this local bridge. Names, sizes,
/// MIME, native paths and upstream URLs are never supplied by the renderer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanonicalFileMediaRequest {
    pub call_id: String,
    pub directory_ref: String,
    pub cursor: Option<String>,
    pub entry_ref: String,
    pub expected_revision: String,
    pub kind: MediaSourceKind,
}

impl CanonicalFileMediaRequest {
    pub(crate) fn validate(&self) -> Result<(), ClientError> {
        self.listing().map(|_| ())
    }

    fn listing(&self) -> Result<LocalFileListRequest, ClientError> {
        if self.call_id.is_empty() || self.call_id.len() > 96
            || !self.call_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("media_source.request_invalid".into());
        }
        WorkspaceTransferDownloadRequest { workspace_id: "source".into(), entry_ref: self.entry_ref.clone(),
            expected_revision: self.expected_revision.clone(), expected_total_bytes: 0,
            destination_item_ref: "media".into(), destination_choice: None, name: "media".into(), operation_id: self.call_id.clone() }
            .validate().map_err(|_| "media_source.request_invalid")?;
        let request = LocalFileListRequest { directory_ref: self.directory_ref.clone(),
            cursor: self.cursor.clone(), page_size: LOCAL_FILE_REMOTE_PAGE_MAX };
        request.validate().map_err(|_| "media_source.request_invalid")?;
        Ok(request)
    }
}

/// Created only from the current native pinned metadata response and the
/// original admitted component port. It is neither serialized nor a grant.
pub(crate) struct CapturedFileMedia {
    port: Weak<PortLease>,
    scope: Scope,
    session: RemoteAuthenticatedSession,
    request: CanonicalFileMediaRequest,
    entry: LocalFileEntryView,
    mime_type: String,
    operation_id: String,
    result_id: String,
    component_id: String,
    instance_id: String,
}

pub(crate) fn capture_file_media(port: &Arc<PortLease>, request: CanonicalFileMediaRequest,
    _original_work: &NativeWork) -> Result<CapturedFileMedia, ClientError> {
    if !port.is_current() { return Err("remote.request_context_changed".into()); }
    let listing = request.listing()?;
    let (client, scope, session) = port.native_file_context();
    client.check_transfer_session(scope, session)?;
    port.qualify_canonical_media_instance()?;
    let entry = current_entry(client, scope, session, listing, &request)?;
    let mime_type = qualify_entry(&request, &entry)?.to_owned();
    let actor = choice_scope(scope, session)?.actor;
    let operation_id = hash(&("yichen.remote-client.canonical-file-media.v1", &scope.epoch,
        &scope.workspace_id, &actor, &port.instance.component_id, &port.instance.instance_id, &request.call_id))?;
    let result_id = hash(&("yichen.remote-client.private-media-body.v1", &operation_id))?;
    if !port.is_current() { return Err("remote.request_context_changed".into()); }
    Ok(CapturedFileMedia { port: Arc::downgrade(port), scope: scope.clone(), session: session.clone(),
        request, entry, mime_type, operation_id, result_id,
        component_id: port.instance.component_id.clone(), instance_id: port.instance.instance_id.clone() })
}

impl CapturedFileMedia {
    pub(crate) fn component_id(&self) -> &str { &self.component_id }
    pub(crate) fn instance_id(&self) -> &str { &self.instance_id }
    pub(crate) fn result_id(&self) -> &str { &self.result_id }

    fn check_port(&self, port: &Arc<PortLease>) -> Result<(), ClientError> {
        if !self.port.upgrade().is_some_and(|original| Arc::ptr_eq(&original, port))
            || !port.is_current() { return Err("remote.request_context_changed".into()); }
        Ok(())
    }

    /// Display retirement after dispatch does not interrupt the original
    /// canonical operation. True source/member/device/session changes still do.
    pub(crate) fn receive(&self, port: Arc<PortLease>, work: NativeWork,
        config: NativeFileConfig, explicit_resume: bool) -> Result<NativeMediaFile, ClientError> {
        let (client, scope, session) = port.native_file_context();
        if !self.port.upgrade().is_some_and(|original| Arc::ptr_eq(&original, &port))
            || scope.epoch != self.scope.epoch || scope.workspace_id != self.scope.workspace_id
            || scope.source_revision != self.scope.source_revision || session != &self.session {
            return Err("remote.request_context_changed".into());
        }
        port.check_captured_source()?;
        client.check_transfer_session(scope, session)?;
        let owner = choice_scope(scope, session)?;
        let bulk = client.core.native_file_owner.begin_bulk()?;
        let native = client.core.native_file_owner.acquire(&client.core.root, config)
            .map_err(|_| "transfer.storage_unavailable")?;
        let total_bytes = self.entry.byte_length.ok_or("media_source.request_invalid")?;
        let expected = PublishedSourceExpectation::File { entry_ref: self.entry.entry_ref.clone(),
            expected_revision: self.entry.revision.clone(), total_bytes };
        let receive = || ReceiverRequest { source_id: &scope.workspace_id, actor: &owner.actor,
            storage_owner: &owner.storage_owner, operation_id: &self.operation_id, source: None,
            published_source: Some(&expected), total_bytes: Some(total_bytes), expected_sha256: None };
        let purpose = DestinationPurpose::PrivateMediaResult { result_id: self.result_id.clone(),
            component_id: self.component_id.clone(), originating_instance_id: self.instance_id.clone(),
            entry_ref: self.entry.entry_ref.clone(), expected_revision: self.entry.revision.clone() };
        let prepared = match resume_original_if_present(&native, receive()).map_err(core_error)? {
            Some(prepared) => prepared,
            None => {
                self.check_port(&port)?;
                let (parent, _private, parent_path) = native.cache_parent(&owner.storage_owner, true)
                    .map_err(|_| "transfer.storage_unavailable")?;
                let parent_entity = entity(parent.snapshot().map_err(native_error)?).map_err(native_error)?;
                prepare_held(&native, receive(), HeldDestination { parent, parent_entity, parent_path,
                    file_name: format!("{}.body", self.result_id), purpose: purpose.clone() }).map_err(core_error)?
            }
        };
        if prepared.preparation().purpose != purpose { return Err("transfer.conflict".into()); }
        if prepared.facts().enqueue_request.is_none() { self.check_port(&port)?; }
        let chunk_bytes = match &prepared.facts().enqueue_request {
            Some(original) => original.chunk_bytes,
            None => yichen_transfer::select_new_transfer_chunk_bytes(total_bytes, Default::default()).map_err(core_error)?,
        };
        let enqueue = TransferEnqueueRequest { operation_id: self.operation_id.clone(), chunk_bytes,
            resource: TransferResourceRequest::FileDownload { entry_ref: self.entry.entry_ref.clone(),
                expected_revision: self.entry.revision.clone(), receiver: prepared.preparation().receiver.clone() } };
        enqueue.validate().map_err(|_| "media_source.request_invalid")?;
        let result = DownloadDriver::new(client.clone(), scope.clone(), session.clone(), work, bulk)
            .run(prepared, Some(enqueue), explicit_resume, &native);
        let DownloadCompletion::PrivateMedia { descriptor, record_id, receipt, entity_fingerprint, reader } = result.outcome?
            else { return Err("transfer.conflict".into()); };
        qualify_completion(&self.entry, total_bytes, &scope.workspace_id, &self.operation_id,
            &owner.actor, &owner.storage_owner, &descriptor, &receipt)?;
        let file = NativeMediaFile { inner: Arc::new(NativeMediaFileState {
            core: Arc::downgrade(&client.core), port: self.port.clone(), scope: scope.clone(), session: session.clone(), native,
            listing: self.request.listing()?, request: self.request.clone(), entry: self.entry.clone(),
            mime_type: self.mime_type.clone(), component_id: self.component_id.clone(), instance_id: self.instance_id.clone(),
            result_id: self.result_id.clone(), descriptor, record_id, receipt, entity_fingerprint,
            reader: reader.map(Arc::new), released: AtomicBool::new(false), resources_draining: result.resources_draining,
        }) };
        // This is a held result, not permission to publish. The display owner
        // rechecks its view and current metadata before issuing a managed URL.
        Ok(file)
    }
}

fn current_entry(client: &RemoteClient, scope: &Scope, session: &RemoteAuthenticatedSession,
    listing: LocalFileListRequest, request: &CanonicalFileMediaRequest) -> Result<LocalFileEntryView, ClientError> {
    let LocalFilesResult::List { page } = client.send_local_files_read(scope, session, &LocalFilesRead::List { request: listing })?
        else { return Err("remote.response_binding_invalid".into()); };
    let mut matching = page.entries.into_iter().filter(|entry| entry.entry_ref == request.entry_ref);
    let entry = matching.next().ok_or("media_source.reference_invalid")?;
    if matching.next().is_some() || entry.revision != request.expected_revision {
        return Err("media_source.reference_invalid".into());
    }
    qualify_entry(request, &entry)?;
    Ok(entry)
}

fn qualify_entry(request: &CanonicalFileMediaRequest, entry: &LocalFileEntryView)
    -> Result<&'static str, ClientError> {
    if entry.entry_ref != request.entry_ref || entry.revision != request.expected_revision
        || entry.kind != LocalFileEntryKind::File || !entry.allowed_actions.contains(&ServerFileAction::Download)
        || entry.byte_length.is_none_or(|size| size == 0 || size > CoreLimits::default().max_object_bytes)
        || entry.display_name.is_empty() || entry.display_name.chars().count() > 256
        || entry.display_name.chars().any(|character| character.is_control()) {
        return Err("media_source.reference_invalid".into());
    }
    crate::component_media_sources::detected_mime(&entry.display_name, request.kind)
        .ok_or_else(|| "media_source.unsupported_format".into())
}

fn qualify_completion(entry: &LocalFileEntryView, total_bytes: u64, source_id: &str, operation_id: &str,
    actor: &TransferActor, storage_owner: &str,
    descriptor: &UnifiedTransferDescriptor, receipt: &TransferCommitReceipt) -> Result<(), ClientError> {
    descriptor.validate().map_err(|_| "transfer.integrity")?;
    receipt.validate().map_err(|_| "transfer.integrity")?;
    if descriptor.direction != yichen_contracts::TransferDirection::Download
        || descriptor.identity.source_id != source_id || descriptor.identity.idempotency_key != operation_id
        || descriptor.total_bytes != total_bytes
        || descriptor.source.domain != "system.local_file_manager" || descriptor.source.object_id != entry.entry_ref
        || descriptor.source.version != entry.revision || descriptor.source.binding_generation == 0
        || receipt.identity != descriptor.identity || receipt.object.domain != descriptor.sink.domain
        || receipt.object.object_id != descriptor.sink.object_id
        || receipt.object.binding_generation != descriptor.sink.binding_generation
        || receipt.size_bytes != total_bytes || receipt.actor != *actor || receipt.storage_owner != storage_owner
        || receipt.receipt_id != operation_id
        || descriptor.expected_sha256.as_ref().is_some_and(|sha| sha != &receipt.sha256) {
        return Err("transfer.integrity".into());
    }
    Ok(())
}

/// One continuing original result cap. No task state, ordering, execution
/// permit or bulk permit lives in this facade.
#[derive(Clone)]
pub(crate) struct NativeMediaFile { inner: Arc<NativeMediaFileState> }
struct NativeMediaFileState {
    core: Weak<Core>, port: Weak<PortLease>, scope: Scope, session: RemoteAuthenticatedSession, native: Arc<NativeFiles>,
    listing: LocalFileListRequest, request: CanonicalFileMediaRequest, entry: LocalFileEntryView,
    mime_type: String, component_id: String, instance_id: String, result_id: String,
    descriptor: UnifiedTransferDescriptor, record_id: String, receipt: TransferCommitReceipt,
    entity_fingerprint: String, reader: Option<Arc<NativeMediaReader>>, released: AtomicBool,
    resources_draining: bool,
}

impl NativeMediaFile {
    pub(crate) fn display_name(&self) -> &str { &self.inner.entry.display_name }
    pub(crate) fn mime_type(&self) -> &str { &self.inner.mime_type }
    pub(crate) fn size_bytes(&self) -> u64 { self.inner.descriptor.total_bytes }
    pub(crate) fn sha256(&self) -> &str { &self.inner.receipt.sha256 }
    pub(crate) fn resources_draining(&self) -> bool { self.inner.resources_draining }
    pub(crate) fn matches_capture(&self, captured: &CapturedFileMedia) -> bool {
        self.inner.request == captured.request && self.inner.scope.epoch == captured.scope.epoch
            && self.inner.scope.workspace_id == captured.scope.workspace_id && self.inner.session == captured.session
            && self.inner.component_id == captured.component_id && self.inner.instance_id == captured.instance_id
            && self.inner.entry == captured.entry
    }

    /// Once per displayed HTTP response, not once per native chunk. This uses
    /// current original Download metadata, never Preview or an old receipt as a grant.
    pub(crate) fn authorize_read(&self, original_work: Option<&NativeWork>) -> Result<(), ClientError> {
        let client = self.current()?;
        let _work = if original_work.is_none() { Some(client.admit()?) } else { None };
        let port = self.inner.port.upgrade().ok_or("media_source.reference_invalid")?;
        port.qualify_canonical_media_instance()?;
        let entry = current_entry(&client, &self.inner.scope, &self.inner.session,
            self.inner.listing.clone(), &self.inner.request)?;
        if entry.entry_ref != self.inner.entry.entry_ref || entry.revision != self.inner.entry.revision
            || entry.display_name != self.inner.entry.display_name || entry.byte_length != self.inner.entry.byte_length {
            return Err("media_source.reference_invalid".into());
        }
        self.current()?;
        if !port.is_current() { return Err("media_source.reference_invalid".into()); }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), ClientError> {
        self.current()?;
        if let Some(reader) = &self.inner.reader { reader.inspect().map_err(core_error)?; }
        else { self.with_completed(|body| body.inspect())?; }
        self.current()?;
        Ok(())
    }

    pub(crate) fn read_range(&self, offset: u64, length: u32) -> Result<Vec<u8>, ClientError> {
        self.current()?;
        if length == 0 || length > 1_048_576 || offset.checked_add(u64::from(length)).is_none_or(|end| end > self.size_bytes()) {
            return Err("transfer.limited".into());
        }
        let result = if let Some(reader) = &self.inner.reader { reader.read_range(offset, length).map_err(core_error)? }
            else { self.with_completed(|body| body.read_range(offset, length))? };
        self.current()?;
        Ok(result)
    }

    /// Called only on a native worker. Retiring a view does not run filesystem
    /// IO in Drop or cancel its accepted canonical transfer.
    pub(crate) fn release_owned(&self, original_work: Option<&NativeWork>) -> Result<(), ClientError> {
        if self.inner.released.load(Ordering::Acquire) { return Ok(()); }
        let client = self.current_owner()?;
        let _work = if original_work.is_none() { Some(client.admit()?) } else { None };
        if let Some(reader) = &self.inner.reader {
            let owner = choice_scope(&self.inner.scope, &self.inner.session)?;
            reader.release_owned(|| {
                let (_, private, _) = self.inner.native.cache_parent(&owner.storage_owner, false).map_err(native_core_error)?;
                Ok(private)
            }, || self.current_owner().map(|_| ()).map_err(|_| CoreError::AuthorizationDenied)).map_err(core_error)?;
        }
        else { self.with_completed_owned(CompletedBody::remove_owned)?; }
        self.inner.released.store(true, Ordering::Release);
        Ok(())
    }

    /// Removing an exact local private copy needs its current native identity
    /// and recorded held entity, not permission to read the Host source again.
    fn current_owner(&self) -> Result<RemoteClient, ClientError> {
        let client = RemoteClient { core: self.inner.core.upgrade().ok_or("client.stopped")? };
        let inner = client.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped || !inner.identity.as_ref().is_some_and(|material| Arc::ptr_eq(material, &self.inner.scope.material)) {
            return Err("remote.request_context_changed".into());
        }
        drop(inner);
        Ok(client)
    }

    fn current(&self) -> Result<RemoteClient, ClientError> {
        if self.inner.released.load(Ordering::Acquire) { return Err("media_source.reference_invalid".into()); }
        let client = RemoteClient { core: self.inner.core.upgrade().ok_or("client.stopped")? };
        client.check_transfer_session(&self.inner.scope, &self.inner.session)?;
        Ok(client)
    }

    fn with_completed<T>(&self, operation: impl FnOnce(CompletedBody) -> Result<T, CoreError>) -> Result<T, ClientError> {
        self.current()?;
        // The caller owns the original raw control work or bounded Range
        // permit. Reopening this exact read cap is not another client request.
        self.with_completed_owned(operation)
    }

    fn with_completed_owned<T>(&self, operation: impl FnOnce(CompletedBody) -> Result<T, CoreError>) -> Result<T, ClientError> {
        self.current_owner()?;
        let owner = choice_scope(&self.inner.scope, &self.inner.session)?;
        let body = CompletedBody::open_media(&self.inner.native, ResumeOwner { record_id: &self.inner.record_id,
            source_id: &self.inner.scope.workspace_id, actor: &owner.actor, storage_owner: &owner.storage_owner },
            &self.inner.receipt, &self.inner.entity_fingerprint,
            CompletedExpectation { source: &self.inner.descriptor.source, total_bytes: self.size_bytes(), sha256: self.sha256() },
            CompletedMediaExpectation { result_id: &self.inner.result_id, component_id: &self.inner.component_id,
                originating_instance_id: &self.inner.instance_id, entry_ref: &self.inner.entry.entry_ref,
                expected_revision: &self.inner.entry.revision }).map_err(core_error)?;
        operation(body).map_err(core_error)
    }
}

pub(super) struct CompletedMediaExpectation<'a> {
    pub result_id: &'a str, pub component_id: &'a str, pub originating_instance_id: &'a str,
    pub entry_ref: &'a str, pub expected_revision: &'a str,
}

/// Same held completed file on platforms with no cold birth identity too.
/// Reconstruction still uses CompletedBody's real cold-entity requirements.
pub(crate) struct NativeMediaReader { body: Mutex<LiveMediaBody> }
struct LiveMediaBody {
    record: ReceiverRecord<WorkerRecord>, parent: RemoteDirectory, file: Option<RemoteFile>,
    removal: Option<RemoteOwnedStaging>,
    snapshot: ObjectSnapshot, _operation: OperationLease, removed: bool, io_unknown: bool,
}

impl NativeMediaReader {
    pub(super) fn from_confirmed(record: ReceiverRecord<WorkerRecord>, parent: RemoteDirectory,
        file: RemoteFile, operation: OperationLease) -> Result<Self, CoreError> {
        let facts = record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        let descriptor = facts.descriptor.as_ref().ok_or(CoreError::InvalidState)?;
        let receipt = facts.receipt.as_ref().ok_or(CoreError::InvalidState)?;
        if !facts.confirmed || !matches!(prepared.purpose, DestinationPurpose::PrivateMediaResult { .. })
            || descriptor.source.domain != "system.local_file_manager"
            || prepared.source.as_ref() != Some(&descriptor.source) || prepared.total_bytes != Some(descriptor.total_bytes)
            || facts.commit_sha256.as_ref() != Some(&receipt.sha256) || receipt.identity != descriptor.identity
            || receipt.object.domain != descriptor.sink.domain || receipt.object.object_id != descriptor.sink.object_id
            || receipt.object.binding_generation != descriptor.sink.binding_generation
            || receipt.size_bytes != descriptor.total_bytes {
            return Err(CoreError::InvalidState);
        }
        let snapshot = file.snapshot().map_err(native_core_error)?;
        if snapshot.directory || Some(snapshot.length) != prepared.total_bytes
            || entity(snapshot).map_err(native_core_error)? != prepared.selection.staging
            || entity(parent.snapshot().map_err(native_core_error)?).map_err(native_core_error)? != prepared.selection.parent
            || snapshot_revision(snapshot)? != receipt.object.version { return Err(CoreError::Conflict); }
        Ok(Self { body: Mutex::new(LiveMediaBody { record, parent, file: Some(file), removal: None, snapshot, _operation: operation,
            removed: false, io_unknown: false }) })
    }

    fn held(&self) -> Result<std::sync::MutexGuard<'_, LiveMediaBody>, CoreError> {
        self.body.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => CoreError::Conflict,
            std::sync::TryLockError::Poisoned(_) => CoreError::EffectUncertain,
        })
    }

    fn inspect(&self) -> Result<(), CoreError> { self.held()?.current() }

    fn read_range(&self, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        let mut body = self.held()?;
        body.current()?;
        let output = {
            let LiveMediaBody { record, file, snapshot, .. } = &mut *body;
            read_verified_range(file.as_mut().ok_or(CoreError::InvalidState)?, *snapshot, record.facts(), offset, length)?
        };
        body.current()?;
        Ok(output)
    }

    fn release_owned(&self, parent: impl FnOnce() -> Result<RemotePrivateDirectory, CoreError>,
        current_owner: impl Fn() -> Result<(), CoreError>) -> Result<(), CoreError> {
        let mut body = self.held()?;
        if body.removed { return Ok(()); }
        body.current()?;
        let private = parent()?;
        let prepared = body.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if entity(private.snapshot().map_err(native_core_error)?).map_err(native_core_error)? != prepared.selection.parent {
            return Err(CoreError::Conflict);
        }
        let name = prepared.selection.file_name.clone();
        let total_bytes = prepared.total_bytes.ok_or(CoreError::InvalidState)?;
        current_owner()?;
        body.io_unknown = true;
        let file = body.file.take().ok_or(CoreError::EffectUncertain)?;
        body.removal = Some(consume_live_owned(&private, OsStr::new(&name), file, body.snapshot,
            total_bytes).map_err(|_| CoreError::EffectUncertain)?);
        current_owner().map_err(|_| CoreError::EffectUncertain)?;
        body.removal.as_mut().ok_or(CoreError::EffectUncertain)?.remove_owned().map_err(|_| CoreError::EffectUncertain)?;
        current_owner().map_err(|_| CoreError::EffectUncertain)?;
        body.removal = None;
        body.removed = true; body.io_unknown = false;
        Ok(())
    }
}

impl LiveMediaBody {
    fn current(&self) -> Result<(), CoreError> {
        if self.io_unknown { return Err(CoreError::EffectUncertain); }
        if self.removed { return Err(CoreError::InvalidState); }
        let prepared: &Preparation = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if entity(self.parent.snapshot().map_err(native_core_error)?).map_err(native_core_error)? != prepared.selection.parent
            || self.file.as_ref().ok_or(CoreError::InvalidState)?.snapshot().map_err(native_core_error)? != self.snapshot { return Err(CoreError::Conflict); }
        Ok(())
    }
}

fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn hash(value: &impl serde::Serialize) -> Result<String, ClientError> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value).map_err(|_| "media_source.request_invalid")?)))
}
fn native_core_error(error: NativeError) -> CoreError {
    match error { NativeError::Conflict | NativeError::VersionConflict => CoreError::Conflict,
        NativeError::LimitExceeded => CoreError::LimitExceeded, NativeError::EffectUncertain => CoreError::EffectUncertain,
        _ => CoreError::StorageUnavailable }
}
fn native_error(error: NativeError) -> ClientError { core_error(native_core_error(error)) }

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> CanonicalFileMediaRequest { CanonicalFileMediaRequest {
        call_id: "same-call".into(), directory_ref: "d".repeat(64), cursor: None,
        entry_ref: "e".repeat(64), expected_revision: "f".repeat(64), kind: MediaSourceKind::Video,
    } }
    fn entry() -> LocalFileEntryView { LocalFileEntryView { entry_ref: "e".repeat(64),
        display_name: "movie.mp4".into(), kind: LocalFileEntryKind::File, revision: "f".repeat(64),
        byte_length: Some(1_048_577), allowed_actions: vec![ServerFileAction::Download], mutation_actions: None, display_selector: None } }

    #[test]
    fn canonical_media_uses_download_not_preview_and_exact_host_metadata() {
        let request = request(); let entry = entry();
        assert_eq!(qualify_entry(&request, &entry).unwrap(), "video/mp4");
        for altered in [
            LocalFileEntryView { allowed_actions: vec![ServerFileAction::ReadPreview], ..entry.clone() },
            LocalFileEntryView { revision: "a".repeat(64), ..entry.clone() },
            LocalFileEntryView { entry_ref: "a".repeat(64), ..entry.clone() },
            LocalFileEntryView { kind: LocalFileEntryKind::Directory, ..entry.clone() },
            LocalFileEntryView { byte_length: Some(0), ..entry.clone() },
            LocalFileEntryView { byte_length: None, ..entry.clone() },
            LocalFileEntryView { display_name: "movie.html".into(), ..entry.clone() },
        ] { assert!(qualify_entry(&request, &altered).is_err()); }
    }

    #[test]
    fn canonical_media_bridge_has_no_renderer_name_size_path_url_or_provider_fields() {
        let request = request(); assert!(request.listing().is_ok());
        assert!(CanonicalFileMediaRequest { expected_revision: "original-file-revision".into(), ..request.clone() }.listing().is_ok());
        let original = serde_json::json!({"call_id":"same-call", "directory_ref":"d".repeat(64), "cursor":null,
            "entry_ref":"e".repeat(64), "expected_revision":"f".repeat(64), "kind":"video"});
        assert!(serde_json::from_value::<CanonicalFileMediaRequest>(original.clone()).is_ok());
        for field in ["display_name", "size_bytes", "native_path", "url", "provider_ref", "component_id", "instance_id"] {
            let mut altered = original.clone(); altered[field] = serde_json::json!("untrusted");
            assert!(serde_json::from_value::<CanonicalFileMediaRequest>(altered).is_err(), "{field}");
        }
        let mut altered = request; altered.entry_ref = "file:///private/movie.mp4".into();
        assert!(altered.listing().is_err());
    }

    #[test]
    fn canonical_media_body_identity_is_typed_and_operation_bound() {
        let id = hash(&("yichen.remote-client.private-media-body.v1", "original-operation")).unwrap();
        assert!(hex64(&id));
        assert_ne!(id, hash(&("yichen.remote-client.private-media-body.v1", "another-operation")).unwrap());
        assert_ne!(id, hash(&("yichen.remote-client.appearance-body.v1", "original-operation")).unwrap());
    }

    #[test]
    fn canonical_media_purpose_cannot_be_rebound_to_appearance_userdata_or_a_different_file() {
        use super::super::recovery::{Entity, Selection};
        use yichen_contracts::{TransferObjectRef, TransferReceiverIntent};
        let fixture_entity = |id: u8| {
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            { Entity { volume: 1, id: [id; 16], birth: 1 } }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            { Entity::fixture(1, u64::from(id)) }
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let parent_path_native = "C:\\owned-media-fixture".encode_utf16().collect();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let parent_path_native = b"/owned-media-fixture".to_vec();
        let prepared = Preparation { record_id: "a".repeat(64), operation_id: "original-operation".into(),
            source_id: "source".into(), actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            receiver: TransferReceiverIntent { preparation_id: "original-stage".into(), device_id: "device".into(),
                storage_owner: "native-person".into(), destination: TransferObjectRef { domain: "system.local_file_manager".into(),
                    object_id: "original-stage".into(), version: "prepared-version".into(), binding_generation: 1 } },
            source: None, published_source: Some(PublishedSourceExpectation::File { entry_ref: "e".repeat(64),
                expected_revision: "original-file-revision".into(), total_bytes: 9 }), total_bytes: Some(9), expected_sha256: None,
            purpose: DestinationPurpose::PrivateMediaResult { result_id: "b".repeat(64), component_id: "media.player".into(),
                originating_instance_id: "original-instance".into(), entry_ref: "e".repeat(64), expected_revision: "original-file-revision".into() },
            selection: Selection { parent_path_native, parent: fixture_entity(1), file_name: format!("{}.body", "b".repeat(64)),
                private_directory_name: "private-stage".into(), private_directory: fixture_entity(2),
                staging_name: "content.bin".into(), staging: fixture_entity(3) } };
        prepared.validate().unwrap();
        let mut bound = prepared.clone(); bound.source = Some(TransferObjectRef { domain: "system.local_file_manager".into(),
            object_id: "e".repeat(64), version: "original-file-revision".into(), binding_generation: 19 });
        bound.validate().unwrap();
        for purpose in [
            DestinationPurpose::PrivateAppearanceCache { cache_object_id: "b".repeat(64) },
            DestinationPurpose::PrivateMediaResult { result_id: "c".repeat(64), component_id: "media.player".into(),
                originating_instance_id: "original-instance".into(), entry_ref: "e".repeat(64), expected_revision: "original-file-revision".into() },
            DestinationPurpose::PrivateMediaResult { result_id: "b".repeat(64), component_id: "media.player".into(),
                originating_instance_id: "original-instance".into(), entry_ref: "c".repeat(64), expected_revision: "original-file-revision".into() },
            DestinationPurpose::PrivateMediaResult { result_id: "b".repeat(64), component_id: "media.player".into(),
                originating_instance_id: "original-instance".into(), entry_ref: "e".repeat(64), expected_revision: "different-file-revision".into() },
            DestinationPurpose::PrivateUserDataResult { result_id: "b".repeat(64), component_id: "media.player".into(),
                relative_path: "owned.bin".into(), operation: yichen_contracts::ComponentUserDataDownloadOperation::Read },
        ] { assert!(Preparation { purpose, ..prepared.clone() }.validate().is_err()); }
        assert!(Preparation { source: Some(TransferObjectRef { domain: "pixel.appearance".into(),
            object_id: "e".repeat(64), version: "original-file-revision".into(), binding_generation: 19 }), ..prepared }.validate().is_err());
    }

    #[test]
    fn canonical_media_receipt_uses_original_sink_entity_but_real_post_commit_version() {
        use yichen_contracts::{TransferChecksumAlgorithm, TransferCommitStatus, TransferDirection,
            TransferObjectRef, UnifiedTransferIdentity};
        let entry = entry(); let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "source".into(), transfer_id: "original-transfer".into(), idempotency_key: "original-operation".into() },
            direction: TransferDirection::Download, source: TransferObjectRef { domain: "system.local_file_manager".into(),
                object_id: entry.entry_ref.clone(), version: entry.revision.clone(), binding_generation: 19 },
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "original-stage".into(),
                version: "prepared-entity-version".into(), binding_generation: 1 },
            total_bytes: 1_048_577, chunk_bytes: 32_768, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        let receipt = TransferCommitReceipt { identity: descriptor.identity.clone(), status: TransferCommitStatus::Committed,
            object: TransferObjectRef { version: "real-post-commit-version".into(), ..descriptor.sink.clone() },
            storage_owner: "native-person".into(), actor: actor.clone(), size_bytes: descriptor.total_bytes,
            sha256: "a".repeat(64), receipt_id: "original-operation".into() };
        let check = |descriptor: &UnifiedTransferDescriptor, receipt: &TransferCommitReceipt| qualify_completion(&entry,
            1_048_577, "source", "original-operation", &actor, "native-person", descriptor, receipt);
        assert!(check(&descriptor, &receipt).is_ok());
        for altered in [
            TransferCommitReceipt { object: TransferObjectRef { object_id: "other-stage".into(), ..receipt.object.clone() }, ..receipt.clone() },
            TransferCommitReceipt { actor: TransferActor::ServerMember { member_id: "other-member".into(), device_id: "device".into() }, ..receipt.clone() },
            TransferCommitReceipt { storage_owner: "other-native-person".into(), ..receipt.clone() },
            TransferCommitReceipt { receipt_id: "other-operation".into(), ..receipt.clone() },
        ] { assert!(check(&descriptor, &altered).is_err()); }
        for altered in [
            UnifiedTransferDescriptor { source: TransferObjectRef { domain: "pixel.appearance".into(), ..descriptor.source.clone() }, ..descriptor.clone() },
            UnifiedTransferDescriptor { source: TransferObjectRef { binding_generation: 20, object_id: "b".repeat(64), ..descriptor.source.clone() }, ..descriptor.clone() },
            UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { source_id: "another-source".into(), ..descriptor.identity.clone() }, ..descriptor.clone() },
            UnifiedTransferDescriptor { expected_sha256: Some("b".repeat(64)), ..descriptor.clone() },
        ] { assert!(check(&altered, &receipt).is_err()); }
    }
}
