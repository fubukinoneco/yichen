#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use yichen_components::NetworkComponentInstanceOwner;
use yichen_contracts::{
    ComponentUserDataDownloadOperation, ComponentUserDataPreparation, TransferEnqueueRequest,
    TransferResourceRequest, TransferTaskBinding, TransferTaskStatus, TransferTaskTicket,
    TransferActor, TransferCommitReceipt, TransferCommitStatus, TransferDirection,
    TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity,
};
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};
use yichen_transfer::{CanonicalTransferPurpose, ComponentUserDataBinding};

use super::*;

pub(crate) const USER_DATA_BULK_DOMAIN: &str = yichen_contracts::COMPONENT_USER_DATA_TRANSFER_DOMAIN;
const USER_DATA_COPY_BYTES: u32 = 32 * 1024;

#[path = "component_user_data_bulk_native.rs"]
pub(crate) mod native;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UserDataBulkIntent {
    Read,
    List,
    AtomicReplace,
}

/// Binding evidence only. The caller retains the original authenticated
/// component operation/use; this leaf neither admits nor retains an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CapturedUserDataBulkCall {
    scope: MemberComponentDataScope,
    host_owner_person_id: String,
    host_storage_owner: String,
    actor: TransferActor,
    identity: UnifiedTransferIdentity,
    originating_instance_id: String,
    relative_path: String,
    intent: UserDataBulkIntent,
}

impl CapturedUserDataBulkCall {
    pub(crate) fn from_captured_owner(
        host_person_id: &str,
        host_storage_owner: &str,
        owner: &NetworkComponentInstanceOwner,
        actor: &TransferActor,
        identity: &UnifiedTransferIdentity,
        originating_instance_id: &str,
        relative_path: &str,
        intent: UserDataBulkIntent,
    ) -> Result<Self, &'static str> {
        let scope = MemberComponentDataScope::from_network_owner(host_person_id, owner)?;
        identity
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        actor
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        if !matches!(actor, TransferActor::ServerMember { member_id, device_id }
            if member_id == scope.member_id() && device_id == &owner.device_id)
            || identity.source_id != owner.workspace_id
            || originating_instance_id.is_empty()
            || originating_instance_id.len() > 128
            || host_storage_owner.is_empty()
            || host_storage_owner.len() > 128
        {
            return Err("component.user_data_bulk_binding_invalid");
        }
        relative_segments(relative_path, intent == UserDataBulkIntent::List)?;
        Ok(Self {
            scope,
            host_owner_person_id: host_person_id.to_owned(),
            host_storage_owner: host_storage_owner.to_owned(),
            actor: actor.clone(),
            identity: identity.clone(),
            originating_instance_id: originating_instance_id.to_owned(),
            relative_path: relative_path.to_owned(),
            intent,
        })
    }

    pub(crate) fn scope(&self) -> &MemberComponentDataScope {
        &self.scope
    }

    pub(crate) fn identity(&self) -> &UnifiedTransferIdentity {
        &self.identity
    }

    pub(crate) fn actor(&self) -> &TransferActor {
        &self.actor
    }

    pub(crate) fn relative_path(&self) -> &str {
        &self.relative_path
    }

    pub(crate) fn originating_instance_id(&self) -> &str {
        &self.originating_instance_id
    }

    pub(crate) fn intent(&self) -> UserDataBulkIntent {
        self.intent
    }

    pub(crate) fn canonical_purpose(&self) -> CanonicalTransferPurpose {
        let binding = ComponentUserDataBinding { contract_version: 1,
            host_owner_person_id: self.host_owner_person_id.clone(),
            host_personal_workspace_id: self.host_storage_owner.clone(),
            member_id: self.scope.member_id().to_owned(), component_id: self.scope.component_id().to_owned(),
            originating_instance_id: self.originating_instance_id.clone(), relative_path: self.relative_path.clone() };
        match self.intent {
            UserDataBulkIntent::Read => CanonicalTransferPurpose::ComponentUserDataDownload {
                binding, operation: ComponentUserDataDownloadOperation::Read },
            UserDataBulkIntent::List => CanonicalTransferPurpose::ComponentUserDataDownload {
                binding, operation: ComponentUserDataDownloadOperation::List },
            UserDataBulkIntent::AtomicReplace => CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding),
        }
    }

    /// Only the original authenticated task owner supplies these journal facts
    /// after checking current authority. Reopening a view is not involved.
    pub(crate) fn from_original_task(purpose: &CanonicalTransferPurpose,
        descriptor: &UnifiedTransferDescriptor, actor: &TransferActor, host_storage_owner: &str)
        -> Result<Self, &'static str> {
        purpose.validate_task(descriptor, actor).map_err(|_| "component.user_data_bulk_binding_invalid")?;
        let (binding, intent) = match purpose {
            CanonicalTransferPurpose::ComponentUserDataDownload { binding, operation } => (binding, match operation {
                ComponentUserDataDownloadOperation::Read => UserDataBulkIntent::Read,
                ComponentUserDataDownloadOperation::List => UserDataBulkIntent::List,
            }),
            CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding) => (binding, UserDataBulkIntent::AtomicReplace),
            _ => return Err("component.user_data_bulk_binding_invalid"),
        };
        let scope = MemberComponentDataScope::from_native_owner(&binding.host_owner_person_id,
            &descriptor.identity.source_id, &binding.member_id, &binding.component_id)?;
        if host_storage_owner != binding.host_personal_workspace_id { return Err("component.user_data_bulk_binding_invalid"); }
        Ok(Self { scope, host_owner_person_id: binding.host_owner_person_id.clone(),
            host_storage_owner: host_storage_owner.to_owned(), actor: actor.clone(), identity: descriptor.identity.clone(),
            originating_instance_id: binding.originating_instance_id.clone(), relative_path: binding.relative_path.clone(), intent })
    }

    fn matches_request(&self, request: &TransferEnqueueRequest) -> bool {
        if request.operation_id != self.identity.idempotency_key { return false; }
        let (component, instance, path, intent) = match &request.resource {
            TransferResourceRequest::ComponentUserDataDownload { component_id, instance_id, relative_path, operation, .. } =>
                (component_id, instance_id, relative_path, match operation {
                    ComponentUserDataDownloadOperation::Read => UserDataBulkIntent::Read,
                    ComponentUserDataDownloadOperation::List => UserDataBulkIntent::List }),
            TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { component_id, instance_id, relative_path, .. } =>
                (component_id, instance_id, relative_path, UserDataBulkIntent::AtomicReplace),
            _ => return false,
        };
        component == self.scope.component_id() && instance == &self.originating_instance_id
            && path == &self.relative_path && intent == self.intent
    }

    pub(crate) fn missing_response(&self, request: &TransferEnqueueRequest) -> Result<ComponentUserDataPreparation, &'static str> {
        if self.intent != UserDataBulkIntent::Read || !self.matches_request(request) {
            return Err("component.user_data_bulk_binding_invalid");
        }
        let response = ComponentUserDataPreparation::Missing { operation_id: request.operation_id.clone(),
            request_fingerprint: request.fingerprint().map_err(|_| "component.user_data_bulk_binding_invalid")? };
        response.validate_for(request).map_err(|_| "component.user_data_bulk_binding_invalid")?;
        Ok(response)
    }
}

/// An immutable capture of the original owner result, held by the original
/// canonical task's source lifetime. It is not another userdata fact store.
#[derive(Clone)]
pub(crate) struct CapturedUserDataBulkSource {
    call: CapturedUserDataBulkCall,
    object: TransferObjectRef,
    bytes: Arc<Vec<u8>>,
    sha256: String,
    prepared_fingerprint: String,
}

impl CapturedUserDataBulkSource {
    fn new(call: CapturedUserDataBulkCall, bytes: Vec<u8>) -> Result<Self, &'static str> {
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let object_id = fingerprint(&("yichen.component.user-data.capture.v1", &call))?;
        let object = TransferObjectRef {
            domain: USER_DATA_BULK_DOMAIN.to_owned(),
            object_id,
            version: sha256.clone(),
            binding_generation: 1,
        };
        object
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        let prepared_fingerprint = download_prepared_fingerprint(
            &call, &object, bytes.len() as u64, &sha256,
        )?;
        Ok(Self {
            call,
            object,
            bytes: Arc::new(bytes),
            sha256,
            prepared_fingerprint,
        })
    }

    pub(crate) fn call(&self) -> &CapturedUserDataBulkCall {
        &self.call
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }

    pub(crate) fn prepared_fingerprint(&self) -> &str {
        &self.prepared_fingerprint
    }

    pub(crate) fn ready_response(&self, request: &TransferEnqueueRequest, binding: TransferTaskBinding,
        ticket: TransferTaskTicket, task: TransferTaskStatus) -> Result<ComponentUserDataPreparation, &'static str> {
        if !self.call.matches_request(request) || binding.descriptor.source != self.object
            || binding.descriptor.identity != self.call.identity || binding.context.actor != self.call.actor
            || binding.descriptor.total_bytes != self.bytes.len() as u64
            || binding.descriptor.expected_sha256.as_deref() != Some(self.sha256.as_str()) {
            return Err("component.user_data_bulk_binding_invalid");
        }
        ready_response(request, binding, ticket, task, &self.prepared_fingerprint)
    }
}

pub(crate) fn download_prepared_fingerprint(call: &CapturedUserDataBulkCall,
    object: &TransferObjectRef, total_bytes: u64, sha256: &str) -> Result<String, &'static str> {
    let max_bytes = match call.intent {
        UserDataBulkIntent::Read => yichen_contracts::COMPONENT_USER_DATA_TRANSFER_MAX_BYTES,
        UserDataBulkIntent::List => yichen_contracts::COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES,
        UserDataBulkIntent::AtomicReplace => return Err("component.user_data_bulk_binding_invalid"),
    };
    object.validate().map_err(|_| "component.user_data_bulk_binding_invalid")?;
    yichen_contracts::validate_transfer_sha256(sha256)
        .map_err(|_| "component.user_data_bulk_binding_invalid")?;
    if object.domain != USER_DATA_BULK_DOMAIN || object.version != sha256
        || object.object_id != fingerprint(&("yichen.component.user-data.capture.v1", call))?
        || object.binding_generation != 1 || total_bytes > max_bytes {
        return Err("component.user_data_bulk_binding_invalid");
    }
    fingerprint(&("yichen.component.user-data.prepared-source.v1", call, object, total_bytes, sha256))
}

impl TransferSource for CapturedUserDataBulkSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.bytes.len() as u64,
        })
    }

    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.object || length > yichen_contracts::TRANSFER_CHUNK_BYTES {
            return Err(CoreError::Conflict);
        }
        let start = usize::try_from(offset).map_err(|_| CoreError::InvalidContract)?;
        let end = start
            .checked_add(length as usize)
            .ok_or(CoreError::InvalidContract)?;
        self.bytes
            .get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or(CoreError::InvalidContract)
    }
}

/// Constructed before dispatch from the sealed client source and the original
/// canonical stage. No wire claim can deserialize into this preparation.
pub(crate) struct PreparedUserDataBulkReplace {
    call: CapturedUserDataBulkCall,
    client_source: SourceSnapshot,
    committed_stage: TransferObjectRef,
    sha256: String,
    prepared_fingerprint: String,
}

impl PreparedUserDataBulkReplace {
    pub(crate) fn new(
        call: CapturedUserDataBulkCall,
        client_source: SourceSnapshot,
        committed_stage: TransferObjectRef,
        sha256: String,
    ) -> Result<Self, &'static str> {
        if call.intent != UserDataBulkIntent::AtomicReplace {
            return Err("component.user_data_bulk_binding_invalid");
        }
        if client_source.total_bytes > MAX_FILE_BYTES as u64 {
            return Err("component.user_data_file_too_large");
        }
        client_source
            .object
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        committed_stage
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        yichen_contracts::validate_transfer_sha256(&sha256)
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        if client_source.object.domain != USER_DATA_BULK_DOMAIN
            || client_source.object.version != sha256
            || committed_stage.domain != USER_DATA_BULK_DOMAIN
        {
            return Err("component.user_data_bulk_binding_invalid");
        }
        let prepared_fingerprint = fingerprint(&(
            "yichen.component.user-data.prepared-replace.v1",
            &call,
            &client_source.object,
            &committed_stage,
            client_source.total_bytes,
            &sha256,
        ))?;
        Ok(Self {
            call,
            client_source,
            committed_stage,
            sha256,
            prepared_fingerprint,
        })
    }

    pub(crate) fn call(&self) -> &CapturedUserDataBulkCall {
        &self.call
    }

    pub(crate) fn prepared_fingerprint(&self) -> &str {
        &self.prepared_fingerprint
    }

    pub(crate) fn ready_response(&self, request: &TransferEnqueueRequest, binding: TransferTaskBinding,
        ticket: TransferTaskTicket, task: TransferTaskStatus) -> Result<ComponentUserDataPreparation, &'static str> {
        if !self.call.matches_request(request) || binding.descriptor.identity != self.call.identity
            || binding.context.actor != self.call.actor || binding.descriptor.source != self.client_source.object
            || binding.descriptor.sink != self.committed_stage {
            return Err("component.user_data_bulk_binding_invalid");
        }
        ready_response(request, binding, ticket, task, &self.prepared_fingerprint)
    }

    /// The composition root first checks the original task/purpose and its
    /// current authority. This checks its exact receipt and reads one bounded
    /// immutable business input; it does not redispatch a transfer or mutation.
    pub(crate) fn verify_original_upload(
        self,
        descriptor: &UnifiedTransferDescriptor,
        receipt: &TransferCommitReceipt,
        original_prepared_fingerprint: &str,
        source: &mut dyn TransferSource,
    ) -> Result<VerifiedUserDataBulkReplace, &'static str> {
        descriptor
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        receipt
            .validate()
            .map_err(|_| "component.user_data_bulk_binding_invalid")?;
        if original_prepared_fingerprint != self.prepared_fingerprint
            || descriptor.identity != self.call.identity
            || descriptor.direction != TransferDirection::Upload
            || descriptor.source != self.client_source.object
            || descriptor.sink != self.committed_stage
            || descriptor.total_bytes != self.client_source.total_bytes
            || descriptor.expected_sha256.as_deref() != Some(self.sha256.as_str())
            || receipt.identity != descriptor.identity
            || receipt.status != TransferCommitStatus::Committed
            || receipt.object != self.committed_stage
            || receipt.actor != self.call.actor
            || receipt.storage_owner != self.call.host_storage_owner
            || receipt.size_bytes != self.client_source.total_bytes
            || receipt.sha256 != self.sha256
        {
            return Err("component.user_data_bulk_binding_invalid");
        }
        let expected = SourceSnapshot {
            object: self.committed_stage.clone(),
            total_bytes: self.client_source.total_bytes,
        };
        if source.describe().map_err(source_error)? != expected {
            return Err("component.user_data_bulk_source_changed");
        }
        let total = usize::try_from(expected.total_bytes)
            .map_err(|_| "component.user_data_file_too_large")?;
        let mut bytes = Vec::with_capacity(total);
        let mut hash = Sha256::new();
        while bytes.len() < total {
            let length = (total - bytes.len()).min(USER_DATA_COPY_BYTES as usize) as u32;
            let chunk = source
                .read_chunk(&expected.object, bytes.len() as u64, length)
                .map_err(source_error)?;
            if chunk.len() != length as usize {
                return Err("component.user_data_bulk_integrity_failed");
            }
            hash.update(&chunk);
            bytes.extend_from_slice(&chunk);
        }
        if source.describe().map_err(source_error)? != expected {
            return Err("component.user_data_bulk_source_changed");
        }
        if format!("{:x}", hash.finalize()) != self.sha256 {
            return Err("component.user_data_bulk_integrity_failed");
        }
        Ok(VerifiedUserDataBulkReplace {
            call: self.call,
            bytes,
        })
    }
}

fn ready_response(request: &TransferEnqueueRequest, binding: TransferTaskBinding,
    ticket: TransferTaskTicket, task: TransferTaskStatus, prepared_fingerprint: &str)
    -> Result<ComponentUserDataPreparation, &'static str> {
    let response = ComponentUserDataPreparation::Ready { binding, ticket, task,
        request_fingerprint: request.fingerprint().map_err(|_| "component.user_data_bulk_binding_invalid")?,
        prepared_fingerprint: prepared_fingerprint.to_owned() };
    response.validate_for(request).map_err(|_| "component.user_data_bulk_binding_invalid")?;
    Ok(response)
}

/// A consumed, verified input to the existing owner atomic replacement.
/// Replays/unknown effects remain the original control operation's concern.
pub(crate) struct VerifiedUserDataBulkReplace {
    call: CapturedUserDataBulkCall,
    bytes: Vec<u8>,
}

impl DesktopComponentUserDataState {
    pub(crate) fn capture_member_bulk(
        &self,
        call: CapturedUserDataBulkCall,
    ) -> Result<Option<CapturedUserDataBulkSource>, &'static str> {
        let bytes = match call.intent {
            UserDataBulkIntent::Read => {
                let Some(bytes) = self.read_member(&call.scope, &call.relative_path)?.bytes else {
                    return Ok(None);
                };
                bytes
            }
            UserDataBulkIntent::List => {
                let listing = self.list_member(&call.scope, &call.relative_path)?;
                if listing.entries.iter().any(|entry| entry.name.chars().count() == 0
                    || entry.name.chars().count() > 128
                    || entry.size_bytes.is_some_and(|size| size > MAX_FILE_BYTES as u64)) {
                    return Err("component.user_data_bulk_result_invalid");
                }
                serde_json::to_vec(&listing)
                    .map_err(|_| "component.user_data_bulk_result_invalid")?
            }
            UserDataBulkIntent::AtomicReplace => {
                return Err("component.user_data_bulk_binding_invalid");
            }
        };
        let max_bytes = if call.intent == UserDataBulkIntent::List {
            yichen_contracts::COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES as usize
        } else { MAX_FILE_BYTES };
        if bytes.len() > max_bytes { return Err("component.user_data_bulk_result_invalid"); }
        CapturedUserDataBulkSource::new(call, bytes).map(Some)
    }

    /// Called once through the original mutation sequence/idempotency owner,
    /// with its accepted use still held and its true authority checked.
    pub(crate) fn atomic_replace_member_verified(
        &self,
        replacement: VerifiedUserDataBulkReplace,
    ) -> Result<ComponentUserDataMutationResult, &'static str> {
        self.atomic_replace_member(
            &replacement.call.scope,
            &replacement.call.relative_path,
            &replacement.bytes,
        )?;
        Ok(ComponentUserDataMutationResult { applied: true })
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String, &'static str> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| "component.user_data_bulk_binding_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(crate) fn source_error(error: CoreError) -> &'static str {
    match error {
        CoreError::Conflict => "component.user_data_bulk_source_changed",
        CoreError::Revoked | CoreError::AuthorizationDenied => "remote.component_access_denied",
        CoreError::Integrity => "component.user_data_bulk_integrity_failed",
        CoreError::EffectUncertain => "remote.mutation_effect_uncertain",
        _ => "component.user_data_bulk_source_unavailable",
    }
}

#[cfg(test)]
#[path = "component_user_data_bulk_tests.rs"]
mod tests;
