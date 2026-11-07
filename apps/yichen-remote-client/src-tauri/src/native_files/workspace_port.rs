//! Native-held sources for the shell's two existing file transfer contracts.
//! Queue/order/status/receipt remain exclusively in the original Host task.
#[path = "source_checkpoint.rs"]
pub(super) mod source_checkpoint;
use std::{collections::BTreeMap, path::PathBuf, sync::{Arc, Mutex}, time::{Duration, Instant}};

use sha2::{Digest, Sha256};
use yichen_contracts::{TransferActor, TransferCommitReceipt, TransferDirection, TransferEnqueueRequest,
    TransferManagementRequest, TransferManagementResponse, TransferResourceRequest, UnifiedTransferState,
    WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView, WorkspaceTransferUploadRequest};
use yichen_interconnect::client::{ClientError, transfer_task_view};
use yichen_transfer::core::TransferSource;

use crate::{RemoteClient, workspace_file_transfer::WorkspaceFileTransferOperation};
use super::{choices::ChoiceScope, client_picker::choice_scope,
    download_driver::{DownloadCompletion, DownloadDriver, core_error}, picker::HeldChoice,
    picker_contract::FilePickPurpose, platform::{NativeFileConfig, NativeFiles},
    preparation::{ReceiverRequest, prepare_held, resume_original_if_present},
    receiver_expectation::PublishedSourceExpectation, source::HeldSource,
    upload_driver::{NativeUploadDriver, NativeUploadIntent}};
use source_checkpoint::{NativeUploadCheckpoint, UploadPreparation};

const HELD_UPLOAD_LIMIT: usize = 32;

#[derive(Clone, PartialEq, Eq)]
struct UploadOwner {
    identity_epoch: String,
    source_id: String,
    actor: TransferActor,
    storage_owner: String,
}
impl From<&ChoiceScope> for UploadOwner {
    fn from(scope: &ChoiceScope) -> Self {
        Self { identity_epoch: scope.identity_epoch.clone(), source_id: scope.source_id.clone(),
            actor: scope.actor.clone(), storage_owner: scope.storage_owner.clone() }
    }
}
impl UploadOwner {
    fn belongs_to(&self, scope: &crate::state::Scope) -> bool {
        self.identity_epoch == scope.epoch && self.source_id == scope.workspace_id
            && self.storage_owner == scope.material.identity.identity().person_id().as_str()
            && matches!(&self.actor, TransferActor::ServerMember { device_id, .. }
                if device_id == scope.material.device.license().device_id().as_str())
    }
}

struct OriginalUpload<T> {
    owner: UploadOwner,
    request: WorkspaceTransferUploadRequest,
    held: Mutex<Option<T>>,
}

/// Bounded ownership slots in the existing picker, not a task cache or queue.
/// No execution permit, client/Core, order or transfer status is stored here.
trait OriginalUploadCap { fn is_live(&self) -> bool; }
struct OriginalUploads<T> { entries: Mutex<BTreeMap<String, Arc<OriginalUpload<T>>>> }
impl<T> Default for OriginalUploads<T> {
    fn default() -> Self { Self { entries: Mutex::new(BTreeMap::new()) } }
}
impl<T: OriginalUploadCap> OriginalUploads<T> {
    fn original_for(&self, scope: &crate::state::Scope, request: &WorkspaceTransferUploadRequest)
        -> Result<Option<Arc<OriginalUpload<T>>>, ClientError> {
        let entries = self.entries.try_lock().map_err(|_| "remote.control_busy")?;
        let mut matching = entries.values().filter(|original| original.owner.belongs_to(scope)
            && original.request.operation_id == request.operation_id);
        let Some(original) = matching.next() else { return Ok(None); };
        if matching.next().is_some() { return Err("remote.request_context_changed".into()); }
        if &original.request != request { return Err("transfer.conflict".into()); }
        Ok(Some(original.clone()))
    }

    fn reserve(&self, scope: &ChoiceScope, request: &WorkspaceTransferUploadRequest)
        -> Result<Arc<OriginalUpload<T>>, ClientError> {
        let owner = UploadOwner::from(scope);
        let encoded = serde_json::to_vec(&("yichen.remote-client.original-upload-cap.v1",
            &owner.identity_epoch, &owner.source_id, &owner.actor, &owner.storage_owner, &request.operation_id))
            .map_err(|_| "transfer.invalid_request")?;
        let key = format!("{:x}", Sha256::digest(encoded));
        let mut entries = self.entries.try_lock().map_err(|_| "remote.control_busy")?;
        if let Some(original) = entries.get(&key) {
            if original.owner != owner || &original.request != request { return Err("transfer.conflict".into()); }
            return Ok(original.clone());
        }
        // An authentication change may release only inactive caps from the
        // old native owner. It never cancels a Host task or deletes a file.
        entries.retain(|_, original| {
            let old_owner = original.owner.identity_epoch != owner.identity_epoch
                || (original.owner.source_id == owner.source_id && original.owner != owner);
            if Arc::strong_count(original) != 1 { return true; }
            match original.held.try_lock() {
                Ok(held) => !old_owner && held.as_ref().is_some_and(OriginalUploadCap::is_live),
                Err(_) => true,
            }
        });
        if entries.len() >= HELD_UPLOAD_LIMIT { return Err("transfer.limited".into()); }
        let original = Arc::new(OriginalUpload { owner, request: request.clone(), held: Mutex::new(None) });
        entries.insert(key, original.clone());
        Ok(original)
    }

    fn remove_if_empty(&self, original: &Arc<OriginalUpload<T>>) {
        if let Ok(held) = original.held.try_lock() && held.is_none()
            && let Ok(mut entries) = self.entries.try_lock() {
            entries.retain(|_, value| !Arc::ptr_eq(value, original));
        }
    }
}

struct HeldWorkspaceUpload { source: Option<HeldSource>, intent: Option<NativeUploadIntent>, native_locator: Option<PathBuf>,
    checkpoint_owner: Option<source_checkpoint::UploadOwner> }
impl OriginalUploadCap for HeldWorkspaceUpload {
    fn is_live(&self) -> bool { self.source.is_some() }
}

#[derive(Default)]
pub(crate) struct WorkspaceUploads {
    originals: OriginalUploads<HeldWorkspaceUpload>,
    #[cfg(feature = "owned-consumer-fixture")]
    after_verified_stop: Mutex<Option<(String, usize)>>,
}
#[cfg(feature = "owned-consumer-fixture")]
impl WorkspaceUploads {
    pub(crate) fn arm_after_verified(&self, operation: &str, count: usize) -> Result<(), ClientError> {
        if count == 0 { return Err("transfer.invalid_request".into()); }
        *self.after_verified_stop.lock().map_err(|_| "remote.control_busy")? = Some((operation.into(), count));
        Ok(())
    }
    pub(crate) fn after_verified(&self, operation: &str, count: usize) -> Result<(), ClientError> {
        let mut stop = self.after_verified_stop.lock().map_err(|_| "remote.control_busy")?;
        if stop.as_ref().is_some_and(|(original, threshold)| original == operation && count >= *threshold) {
            stop.take();
            return Err("owned_fixture.upload_after_verified".into());
        }
        Ok(())
    }
}

pub(crate) enum WorkspaceFileChoice {
    Unselected,
    Upload(WorkspaceUploadChoice),
    UploadRecovery,
    Download(Option<WorkspaceDownloadChoice>),
}
pub(crate) struct WorkspaceUploadChoice { original: Arc<OriginalUpload<HeldWorkspaceUpload>> }
pub(crate) struct WorkspaceDownloadChoice { owner: UploadOwner, destination: super::picker::HeldDestination }

/// This native handoff runs before the command's first await/spawn and does
/// not read/hash or authenticate over the network. Fresh authority is still
/// required in the worker before any byte IO or Host effect.
pub(crate) fn capture_upload(client: &RemoteClient, scope: &crate::state::Scope,
    request: &WorkspaceTransferUploadRequest) -> Result<WorkspaceFileChoice, ClientError> {
    let originals = &client.core.native_file_picker.workspace_uploads.originals;
    if let Some(original) = originals.original_for(scope, request)? {
        return captured_original(original);
    }
    let captured = client.core.native_file_picker.capture_workspace_upload(&request.picker_item_ref, scope,
        |owner| originals.reserve(owner, request));
    let (_, choice, original) = match captured {
        Ok(captured) => captured,
        Err(error) => {
            // Another native admission may have moved this ref between the
            // initial lookup and this lock. Recover only that SAME request.
            if error.code() == "client.selection_expired"
                && let Some(original) = originals.original_for(scope, request)? {
                return captured_original(original);
            }
            if error.code() == "client.selection_expired" {
                // Missing volatile picker authority admits only an exact
                // durable lookup after current authentication in the worker.
                return Ok(WorkspaceFileChoice::UploadRecovery);
            }
            return Err(error);
        }
    };
    let HeldChoice::Source { source, native_locator } = choice else {
        originals.remove_if_empty(&original); return Err("client.selection_invalid".into());
    };
    let mut held = original.held.try_lock().map_err(|_| "remote.control_busy")?;
    if held.is_some() { return Err("transfer.conflict".into()); }
    *held = Some(HeldWorkspaceUpload { source: Some(source), intent: None, native_locator: Some(native_locator), checkpoint_owner: None });
    drop(held);
    client.check(scope)?;
    Ok(WorkspaceFileChoice::Upload(WorkspaceUploadChoice { original }))
}

fn captured_original(original: Arc<OriginalUpload<HeldWorkspaceUpload>>) -> Result<WorkspaceFileChoice, ClientError> {
    let held = original.held.try_lock().map_err(|_| "remote.control_busy")?;
    if held.is_none() { return Ok(WorkspaceFileChoice::UploadRecovery); }
    drop(held);
    Ok(WorkspaceFileChoice::Upload(WorkspaceUploadChoice { original }))
}

pub(crate) fn capture_download(client: &RemoteClient, scope: &crate::state::Scope,
    request: &WorkspaceTransferDownloadRequest) -> Result<WorkspaceFileChoice, ClientError> {
    let (chosen, choice) = match client.core.native_file_picker.take_for_workspace(&request.destination_item_ref,
        scope, FilePickPurpose::DownloadDestination) {
        Ok(choice) => choice,
        // A resumed operation may already own its original durable receiver.
        // This grants no new CREATE; the worker must find that exact record.
        Err("client.selection_expired") => return Ok(WorkspaceFileChoice::Download(None)),
        Err(error) => return Err(error.into()),
    };
    let HeldChoice::Destination(destination) = choice else { return Err("client.selection_invalid".into()); };
    if destination.file_name != request.name { return Err("client.selection_invalid".into()); }
    client.check(scope)?;
    Ok(WorkspaceFileChoice::Download(Some(WorkspaceDownloadChoice { owner: UploadOwner::from(&chosen), destination })))
}

pub(crate) fn upload(client: &RemoteClient, operation: WorkspaceFileTransferOperation,
    request: WorkspaceTransferUploadRequest, config: NativeFileConfig) -> Result<WorkspaceTransferTaskView, ClientError> {
    upload_original(client, operation, request, true, ||
        client.core.native_file_owner.acquire(&client.core.root, config).map_err(|_| "transfer.source_unavailable".into()))
}

pub(super) fn resume_upload(client: &RemoteClient, operation: WorkspaceFileTransferOperation,
    request: WorkspaceTransferUploadRequest, native: Arc<NativeFiles>) -> Result<WorkspaceTransferTaskView, ClientError> {
    upload_original(client, operation, request, false, || Ok(native))
}

fn upload_original(client: &RemoteClient, operation: WorkspaceFileTransferOperation,
    request: WorkspaceTransferUploadRequest, explicit_resume: bool,
    native: impl FnOnce() -> Result<Arc<NativeFiles>, ClientError>) -> Result<WorkspaceTransferTaskView, ClientError> {
    request.validate().map_err(|_| "transfer.invalid_request")?;
    if operation.scope.workspace_id != request.workspace_id { return Err("remote.request_context_changed".into()); }
    let mut bulk = operation.bulk;
    if matches!(&operation.choice, WorkspaceFileChoice::UploadRecovery) { bulk.take(); }
    client.check(&operation.scope)?;
    let session = client.authenticated_session_until(&operation.scope, None, Some(Instant::now() + Duration::from_secs(15)))?;
    client.check_transfer_session(&operation.scope, &session)?;
    let owner = choice_scope(&operation.scope, &session)?;
    let original = match operation.choice {
        WorkspaceFileChoice::Upload(captured) => captured.original,
        WorkspaceFileChoice::UploadRecovery => client.core.native_file_picker.workspace_uploads.originals.reserve(&owner, &request)?,
        _ => return Err("client.selection_invalid".into()),
    };
    if original.owner != UploadOwner::from(&owner) || original.request != request {
        return Err("remote.request_context_changed".into());
    }
    let durable_owner = source_checkpoint::UploadOwner { server_id: session.server_id.clone().ok_or("transfer.denied")?,
        source_id: owner.source_id.clone(), actor: owner.actor.clone(), storage_owner: owner.storage_owner.clone() };
    let mut held = original.held.try_lock().map_err(|_| "remote.control_busy")?;
    if held.as_ref().and_then(|prepared| prepared.checkpoint_owner.as_ref()).is_some_and(|original| original != &durable_owner) {
        return Err("remote.request_context_changed".into());
    }
    if let Some(intent) = held.as_ref().and_then(|prepared| prepared.intent.as_ref()) {
        intent.check_checkpoint_owner(&durable_owner)?;
    }
    let native = native()?;
    if held.as_ref().is_none_or(|prepared| prepared.intent.is_none()) {
        let checkpoint = match NativeUploadCheckpoint::open(&native, &durable_owner, &request)? {
            Some(checkpoint) => {
                *held = Some(HeldWorkspaceUpload { source: None, intent: None, native_locator: None,
                    checkpoint_owner: Some(durable_owner.clone()) });
                checkpoint
            }
            None => {
                if !explicit_resume { return Err("transfer.effect_uncertain".into()); }
                let prepared = held.as_ref().ok_or("client.selection_expired")?;
                let source = prepared.source.as_ref().ok_or("client.selection_expired")?;
                let proof = source.proof().map_err(core_error)?;
                if proof.locator != super::platform::encode_path(prepared.native_locator.as_ref().ok_or("client.selection_expired")?)
                    .map_err(source_reopen_error)? { return Err("transfer.conflict".into()); }
                let chunk_bytes = yichen_transfer::select_new_transfer_chunk_bytes(proof.total_bytes, Default::default()).map_err(core_error)?;
                let enqueue = TransferEnqueueRequest { operation_id: request.operation_id.clone(), chunk_bytes,
                    resource: TransferResourceRequest::FileUpload { parent_ref: request.parent_ref.clone(), name: request.name.clone(),
                        overwrite: None, source: proof.object.clone(), total_bytes: proof.total_bytes } };
                let preparation = UploadPreparation::new(durable_owner.clone(), request.clone(), enqueue, proof)?;
                held.as_mut().ok_or("client.selection_expired")?.checkpoint_owner = Some(durable_owner.clone());
                NativeUploadCheckpoint::create(&native, preparation)?
            }
        };
        client.check_transfer_session(&operation.scope, &session)?;
        let prepared = held.as_mut().ok_or("client.selection_expired")?;
        prepared.native_locator.take();
        prepared.intent = Some(NativeUploadIntent::from_checkpoint(checkpoint)?);
    }
    let prepared = held.as_mut().ok_or("client.selection_expired")?;
    // Reauthentication may resume this live cap under the SAME member/device
    // and native identity. The current Host/session/permissions are checked on
    // every IO; an old display revision or session is never used as authority.
    let intent = prepared.intent.as_mut().expect("same original upload request reserved before physical dispatch");
    if !explicit_resume && !intent.originally_dispatched() { return Err("transfer.effect_uncertain".into()); }
    let execution = intent.begin_original_execution()?;
    let driver = match bulk {
        Some(bulk) => NativeUploadDriver::new(client.clone(), operation.scope.clone(), session.clone(), operation.work, bulk),
        None => NativeUploadDriver::new_control(client.clone(), operation.scope.clone(), session.clone(), operation.work),
    }.with_original_execution(execution);
    let finalize = |completion: &super::upload_driver::NativeUploadCompletion| {
            confirmed_task_view(client, &operation.scope, &session, &completion.descriptor.identity,
                TransferDirection::Upload, &completion.descriptor.sink, completion.descriptor.total_bytes,
                &completion.receipt.sha256, Some(&completion.receipt)).map_err(|_| "transfer.effect_uncertain".into())
        };
    let result = driver.run_original(intent, &mut prepared.source, &native, explicit_resume, finalize);
    // Driver owns the actual binary drain. A pause/error retains only the
    // original source cap; it cannot monopolize work or the two-bulk budget.
    if result.outcome.is_ok() { prepared.source.take(); }
    // Durable facts, not an inactive writer, retain the operation. A real tail
    // independently keeps its Arc lease until NativeOwner's actual join.
    prepared.intent.take();
    result.outcome
}

fn source_reopen_error(error: super::platform::NativeError) -> ClientError {
    match error {
        super::platform::NativeError::Conflict | super::platform::NativeError::VersionConflict => "transfer.conflict",
        super::platform::NativeError::LimitExceeded => "transfer.limited",
        _ => "transfer.source_unavailable",
    }.into()
}

#[cfg(all(windows, feature = "owned-consumer-fixture"))]
pub(crate) fn upload_source_snapshot(client: &RemoteClient, scope: &crate::state::Scope,
    request: &WorkspaceTransferUploadRequest, config: NativeFileConfig)
    -> Result<crate::owned_workspace_file_consumer::OwnedUploadSourceSnapshot, ClientError> {
    let session = client.authenticated_session_until(scope, None, Some(Instant::now() + Duration::from_secs(15)))?;
    client.check_transfer_session(scope, &session)?;
    let owner = choice_scope(scope, &session)?;
    let snapshot = |facts: &source_checkpoint::UploadFacts| -> Result<_, ClientError> {
        let prepared = facts.preparation.as_ref().ok_or("transfer.effect_uncertain")?;
        if prepared.owner.server_id != session.server_id.as_deref().ok_or("transfer.denied")?
            || prepared.owner.source_id != owner.source_id || prepared.owner.actor != owner.actor
            || prepared.owner.storage_owner != owner.storage_owner || &prepared.workspace_request != request {
            return Err("remote.request_context_changed".into());
        }
        let bytes = serde_json::to_vec(&prepared.source).map_err(|_| "transfer.effect_uncertain")?;
        Ok(crate::owned_workspace_file_consumer::OwnedUploadSourceSnapshot {
            record_id: prepared.record_id.clone(), identity: prepared.identity.clone(), descriptor: facts.descriptor.clone(),
            accepted_sequence: facts.accepted_sequence, verified_offsets: facts.verified.keys().copied().collect(),
            verified_bytes: facts.verified.values().map(|chunk| u64::from(chunk.length)).sum(),
            source_fingerprint: format!("{:x}", Sha256::digest(bytes)), dispatched: facts.dispatched,
            finish_dispatched: facts.finish_dispatched, receipt: facts.receipt.clone() })
    };
    if let Some(original) = client.core.native_file_picker.workspace_uploads.originals.original_for(scope, request)? {
        let held = original.held.try_lock().map_err(|_| "remote.control_busy")?;
        if let Some(checkpoint) = held.as_ref().and_then(|held| held.intent.as_ref()).and_then(NativeUploadIntent::checkpoint_facts) {
            let result = snapshot(checkpoint)?;
            client.check_transfer_session(scope, &session)?;
            return Ok(result);
        }
    }
    let native = client.core.native_file_owner.acquire(&client.core.root, config).map_err(|_| "transfer.storage_unavailable")?;
    let durable_owner = source_checkpoint::UploadOwner { server_id: session.server_id.clone().ok_or("transfer.denied")?,
        source_id: owner.source_id.clone(), actor: owner.actor.clone(), storage_owner: owner.storage_owner.clone() };
    let record = NativeUploadCheckpoint::open(&native, &durable_owner, request)?.ok_or("transfer.effect_uncertain")?;
    let result = snapshot(record.facts())?;
    client.check_transfer_session(scope, &session)?;
    Ok(result)
}

pub(crate) fn download(client: &RemoteClient, operation: WorkspaceFileTransferOperation,
    request: WorkspaceTransferDownloadRequest, config: NativeFileConfig) -> Result<WorkspaceTransferTaskView, ClientError> {
    request.validate().map_err(|_| "transfer.invalid_request")?;
    if operation.scope.workspace_id != request.workspace_id { return Err("remote.request_context_changed".into()); }
    client.check(&operation.scope)?;
    let session = client.authenticated_session_until(&operation.scope, None, Some(Instant::now() + Duration::from_secs(15)))?;
    client.check_transfer_session(&operation.scope, &session)?;
    let owner = choice_scope(&operation.scope, &session)?;
    let WorkspaceFileChoice::Download(destination) = operation.choice else { return Err("client.selection_invalid".into()); };
    if destination.as_ref().is_some_and(|chosen| chosen.owner != UploadOwner::from(&owner)) {
        return Err("remote.request_context_changed".into());
    }
    let native = client.core.native_file_owner.acquire(&client.core.root, config).map_err(|_| "transfer.storage_unavailable")?;
    let expected = PublishedSourceExpectation::File { entry_ref: request.entry_ref.clone(),
        expected_revision: request.expected_revision.clone(), total_bytes: request.expected_total_bytes };
    let receive = || ReceiverRequest { source_id: &operation.scope.workspace_id, actor: &owner.actor,
        storage_owner: &owner.storage_owner, operation_id: &request.operation_id, source: None,
        published_source: Some(&expected), total_bytes: Some(request.expected_total_bytes), expected_sha256: None };
    // The deterministic original record always wins over the native cap
    // captured at admission. A transport failure is never a fresh CREATE signal.
    let prepared = match resume_original_if_present(&native, receive()).map_err(core_error)? {
        Some(prepared) => prepared,
        None => {
            let destination = destination.ok_or("client.selection_expired")?.destination;
            prepare_held(&native, receive(), destination).map_err(core_error)?
        }
    };
    if prepared.preparation().selection.file_name != request.name { return Err("transfer.conflict".into()); }
    let chunk_bytes = match &prepared.facts().enqueue_request {
        Some(original) => original.chunk_bytes,
        None => yichen_transfer::select_new_transfer_chunk_bytes(request.expected_total_bytes, Default::default()).map_err(core_error)?,
    };
    let enqueue = TransferEnqueueRequest { operation_id: request.operation_id.clone(), chunk_bytes,
        resource: TransferResourceRequest::FileDownload { entry_ref: request.entry_ref,
            expected_revision: request.expected_revision, receiver: prepared.preparation().receiver.clone() } };
    client.check_transfer_session(&operation.scope, &session)?;
    let result = DownloadDriver::new(client.clone(), operation.scope.clone(), session.clone(), operation.work,
        operation.bulk.ok_or("client.selection_invalid")?)
        .run(prepared, Some(enqueue), true, &native);
    let DownloadCompletion::UserFile { record_id: _, receipt, task } = result.outcome?
        else { return Err("transfer.conflict".into()); };
    client.check_transfer_session(&operation.scope, &session).map_err(|_| "transfer.effect_uncertain")?;
    if task.state != UnifiedTransferState::Completed || task.identity != receipt.identity
        || task.direction != TransferDirection::Download || task.total_bytes != request.expected_total_bytes {
        return Err("transfer.effect_uncertain".into());
    }
    let receipt = yichen_contracts::WorkspaceTransferReceipt::from_native(&receipt).map_err(|_| "transfer.effect_uncertain")?;
    Ok(WorkspaceTransferTaskView { workspace_id: operation.scope.workspace_id, task, receipt: Some(receipt) })
}

fn confirmed_task_view(client: &RemoteClient, scope: &crate::state::Scope,
    session: &yichen_contracts::RemoteAuthenticatedSession, identity: &yichen_contracts::UnifiedTransferIdentity,
    direction: TransferDirection, object: &yichen_contracts::TransferObjectRef, total_bytes: u64,
    digest: &str, original_receipt: Option<&TransferCommitReceipt>)
    -> Result<WorkspaceTransferTaskView, ClientError> {
    let response = client.send_transfer_until(scope, session, &TransferManagementRequest::Query { identity: identity.clone() },
        Instant::now() + Duration::from_secs(15))?.response;
    let TransferManagementResponse::Task { task, receipt: Some(receipt), .. } = &response
        else { return Err("transfer.effect_uncertain".into()); };
    let owner = choice_scope(scope, session)?;
    if task.state != UnifiedTransferState::Completed || task.identity != *identity || task.direction != direction
        || task.total_bytes != total_bytes || receipt.identity != *identity || receipt.actor != owner.actor
        || receipt.object != *object || receipt.sha256 != digest || receipt.size_bytes != total_bytes
        || original_receipt.is_some_and(|original| original != receipt) {
        return Err("remote.response_binding_invalid".into());
    }
    receipt.validate().map_err(|_| "transfer.integrity")?;
    client.check_transfer_session(scope, session)?;
    Ok(transfer_task_view(&scope.workspace_id, response)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    impl OriginalUploadCap for u8 { fn is_live(&self) -> bool { true } }

    fn scope() -> ChoiceScope {
        ChoiceScope { identity_epoch: "epoch".into(), source_id: "source".into(), source_revision: "first-view".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            storage_owner: "native-person".into(), session_digest: [1; 32] }
    }
    fn request(operation_id: &str) -> WorkspaceTransferUploadRequest {
        WorkspaceTransferUploadRequest { workspace_id: "source".into(), picker_item_ref: "choice".into(),
            parent_ref: "a".repeat(64), name: "file.bin".into(), operation_id: operation_id.into() }
    }

    #[test]
    fn original_cap_is_same_op_bounded_and_never_replaced_by_reconnect_metadata() {
        let originals = OriginalUploads::<u8>::default();
        let scope = scope(); let request = request("original-operation");
        let first = originals.reserve(&scope, &request).unwrap();
        *first.held.lock().unwrap() = Some(9);
        let mut reconnect = scope.clone(); reconnect.source_revision = "new-view".into(); reconnect.session_digest = [2; 32];
        let same = originals.reserve(&reconnect, &request).unwrap();
        assert!(Arc::ptr_eq(&first, &same)); assert_eq!(*same.held.lock().unwrap(), Some(9));
        let mut conflict = request.clone(); conflict.parent_ref = "b".repeat(64);
        assert_eq!(originals.reserve(&scope, &conflict).err().unwrap().code(), "transfer.conflict");
        let mut changed_member = reconnect; changed_member.actor = TransferActor::ServerMember {
            member_id: "another-member".into(), device_id: "device".into() };
        let other = originals.reserve(&changed_member, &request).unwrap();
        assert!(!Arc::ptr_eq(&first, &other)); assert!(other.held.lock().unwrap().is_none());
        // An inactive old owner cap was detached, not handed to the new member.
        assert_eq!(*first.held.lock().unwrap(), Some(9));
    }

    #[test]
    fn held_caps_have_no_execution_permits_and_unknown_cap_slots_are_not_evicted_for_capacity() {
        let originals = OriginalUploads::<u8>::default(); let scope = scope();
        let mut retained = Vec::new();
        for index in 0..HELD_UPLOAD_LIMIT {
            let original = originals.reserve(&scope, &request(&format!("op-{index}"))).unwrap();
            *original.held.lock().unwrap() = Some(index as u8); retained.push(original);
        }
        assert_eq!(originals.reserve(&scope, &request("healthy-next")).err().unwrap().code(), "transfer.limited");
        assert_eq!(*retained[0].held.lock().unwrap(), Some(0));
        *retained[0].held.lock().unwrap() = None;
        retained.remove(0);
        assert!(originals.reserve(&scope, &request("healthy-next")).is_ok());
    }

    #[test]
    fn another_operation_cannot_prune_an_initial_cap_reservation_before_its_factory_runs() {
        let originals = OriginalUploads::<u8>::default(); let scope = scope();
        let initializing = originals.reserve(&scope, &request("initializing")).unwrap();
        let _other = originals.reserve(&scope, &request("other")).unwrap();
        let same = originals.reserve(&scope, &request("initializing")).unwrap();
        assert!(Arc::ptr_eq(&initializing, &same));
    }

    #[test]
    fn submitted_cap_survives_discard_and_same_op_retry_without_a_new_choice() {
        let originals = OriginalUploads::<u8>::default(); let scope = scope();
        let now = Instant::now(); let mut choices = super::super::choices::Choices::default();
        let reference = choices.insert(scope.clone(), super::super::choices::Purpose::UploadSource, 31, now).unwrap();
        let mut request = request("submitted-before-spawn"); request.picker_item_ref = reference.clone();
        let (_, cap, original) = choices.take_reserved(&reference, super::super::choices::Purpose::UploadSource, now,
            |chosen| originals.reserve(chosen, &request)).unwrap();
        *original.held.lock().unwrap() = Some(cap);
        choices.revoke_source(&scope.source_id); choices.clear();
        assert!(matches!(choices.take(&reference, &scope, super::super::choices::Purpose::UploadSource, now),
            Err(super::super::choices::ChoiceError::Missing)));
        let mut reauthenticated = scope.clone();
        reauthenticated.source_revision = "new-display".into(); reauthenticated.session_digest = [3; 32];
        let retry = originals.reserve(&reauthenticated, &request).unwrap();
        assert!(Arc::ptr_eq(&original, &retry)); assert_eq!(*retry.held.lock().unwrap(), Some(31));
        let mut another_request = request.clone(); another_request.name = "different.bin".into();
        assert_eq!(originals.reserve(&reauthenticated, &another_request).err().unwrap().code(), "transfer.conflict");
        assert_eq!(*original.held.lock().unwrap(), Some(31));
    }

    #[test]
    fn admission_cap_quota_rejects_before_consuming_the_selected_source() {
        let originals = OriginalUploads::<u8>::default(); let scope = scope();
        let mut retained = Vec::new();
        for index in 0..HELD_UPLOAD_LIMIT {
            let original = originals.reserve(&scope, &request(&format!("held-{index}"))).unwrap();
            *original.held.lock().unwrap() = Some(index as u8); retained.push(original);
        }
        let now = Instant::now(); let mut choices = super::super::choices::Choices::default();
        let reference = choices.insert(scope.clone(), super::super::choices::Purpose::UploadSource, 55, now).unwrap();
        let mut request = request("new-cap-at-quota"); request.picker_item_ref = reference.clone();
        let limited = choices.take_reserved(&reference, super::super::choices::Purpose::UploadSource, now,
            |chosen| originals.reserve(chosen, &request));
        assert_eq!(limited.err().unwrap().code(), "transfer.limited");
        assert_eq!(choices.take(&reference, &scope, super::super::choices::Purpose::UploadSource, now), Ok(55));
        assert_eq!(*retained[0].held.lock().unwrap(), Some(0));
    }
}
