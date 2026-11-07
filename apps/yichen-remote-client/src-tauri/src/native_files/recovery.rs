use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use yichen_contracts::{AuthenticatedTransferContext, ComponentUserDataDownloadOperation, TransferActor, TransferCommitReceipt,
    TransferDirection, TransferEnqueueRequest, TransferManagementResponse, TransferObjectRef, TransferReceiverCommitAcceptance, TransferReceiverIntent,
    TransferResourceRequest,
    UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState, VerifiedTransferChunk};
use yichen_transfer::core::CoreLimits;

use super::{journal::RecordError, receiver_expectation::PublishedSourceExpectation};

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use super::unix::Entity;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) type NativePathLocator = Vec<u16>;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) type NativePathLocator = Vec<u8>;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entity {
    pub volume: u64,
    pub id: [u8; 16],
    pub birth: i64,
}

impl Entity {
    pub(super) fn fingerprint(&self) -> Result<String, RecordError> {
        use sha2::Digest;
        let bytes = serde_json::to_vec(&("yichen.remote-client.completed-entity.v1", self))
            .map_err(|_| RecordError::Invalid)?;
        Ok(format!("{:x}", sha2::Sha256::digest(bytes)))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn validate(&self) -> Result<(), RecordError> {
        if self.volume == 0 || self.id == [0; 16] || self.birth <= 0 { return Err(RecordError::Invalid); }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn same_volume(&self, other: &Self) -> bool { self.volume == other.volume }
}

/// Private recovery locator, never a public authorization or renderer DTO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), serde(rename = "parent_path_utf16"))]
    #[cfg_attr(any(target_os = "macos", target_os = "linux"), serde(rename = "parent_path_unix_bytes"))]
    pub parent_path_native: NativePathLocator,
    pub parent: Entity,
    pub file_name: String,
    pub private_directory_name: String,
    pub private_directory: Entity,
    pub staging_name: String,
    pub staging: Entity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DestinationPurpose {
    UserSelected,
    PrivateAppearanceCache { cache_object_id: String },
    PrivateMediaResult { result_id: String, component_id: String, originating_instance_id: String,
        entry_ref: String, expected_revision: String },
    PrivateUserDataResult { result_id: String, component_id: String, relative_path: String,
        operation: ComponentUserDataDownloadOperation },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preparation {
    pub record_id: String,
    pub operation_id: String,
    pub source_id: String,
    pub actor: TransferActor,
    pub receiver: TransferReceiverIntent,
    pub source: Option<TransferObjectRef>,
    #[serde(default)]
    pub published_source: Option<PublishedSourceExpectation>,
    pub total_bytes: Option<u64>,
    pub expected_sha256: Option<String>,
    pub purpose: DestinationPurpose,
    pub selection: Selection,
}

impl Preparation {
    pub(super) fn validate(&self) -> Result<(), RecordError> {
        if !hex64(&self.record_id) { return Err(RecordError::Invalid); }
        UnifiedTransferIdentity { protocol_version: 1, source_id: self.source_id.clone(),
            transfer_id: self.record_id.clone(), idempotency_key: self.operation_id.clone() }
            .validate().map_err(|_| RecordError::Invalid)?;
        self.actor.validate().map_err(|_| RecordError::Invalid)?;
        self.receiver.validate().map_err(|_| RecordError::Invalid)?;
        match (&self.source, &self.published_source, self.total_bytes) {
            (Some(source), None, Some(_)) => source.validate().map_err(|_| RecordError::Invalid)?,
            (source, Some(expected), total_bytes) => {
                expected.validate().map_err(limit_error)?;
                if source.as_ref().is_some_and(|source| !expected.matches_source(source,
                    total_bytes.unwrap_or(u64::MAX), self.expected_sha256.as_deref())) {
                    return Err(RecordError::Invalid);
                }
            }
            _ => return Err(RecordError::Invalid),
        }
        if !matches!(&self.actor, TransferActor::ServerMember { device_id, .. }
            if device_id == &self.receiver.device_id)
            || self.source.as_ref().is_some_and(|source| !matches!(source.domain.as_str(), "system.local_file_manager" | "pixel.appearance" | "component.user_data"))
            || self.receiver.destination.domain != "system.local_file_manager"
            || self.total_bytes.is_some_and(|bytes| bytes > CoreLimits::default().max_object_bytes) {
            return Err(RecordError::Invalid);
        }
        if self.expected_sha256.as_ref().is_some_and(|sha| !hex64(sha))
            || self.source.as_ref().is_some_and(|source| source.domain == "pixel.appearance"
                && (self.expected_sha256.as_ref() != Some(&source.version) || source.binding_generation != 1)) {
            return Err(RecordError::Invalid);
        }
        if let DestinationPurpose::PrivateAppearanceCache { cache_object_id } = &self.purpose
            && (self.source.as_ref().is_none_or(|source| source.domain != "pixel.appearance") || !hex64(cache_object_id)
                || self.selection.file_name != format!("{cache_object_id}.body")) {
            return Err(RecordError::Invalid);
        }
        if let DestinationPurpose::PrivateMediaResult { result_id, component_id, originating_instance_id,
            entry_ref, expected_revision } = &self.purpose {
            yichen_contracts::MediaSourceFingerprintRequest { component_id: component_id.clone(),
                instance_id: originating_instance_id.clone(), source_id: result_id.clone() }
                .validate().map_err(|_| RecordError::Invalid)?;
            if !hex64(result_id) || !hex64(entry_ref)
                || self.selection.file_name != format!("{result_id}.body")
                || !matches!(&self.published_source, Some(PublishedSourceExpectation::File {
                    entry_ref: original_entry, expected_revision: original_revision, total_bytes })
                    if original_entry == entry_ref && original_revision == expected_revision
                        && self.total_bytes == Some(*total_bytes))
                || self.source.as_ref().is_some_and(|source| source.domain != "system.local_file_manager"
                    || &source.object_id != entry_ref || &source.version != expected_revision) {
                return Err(RecordError::Invalid);
            }
        }
        if let DestinationPurpose::PrivateUserDataResult { result_id, component_id, relative_path, operation } = &self.purpose {
            if !hex64(result_id) || self.selection.file_name != format!("{result_id}.body")
                || self.published_source.as_ref().is_none_or(|expected|
                    !expected.matches_userdata_purpose(component_id, relative_path, *operation))
                || self.total_bytes.is_some_and(|bytes| bytes > operation.max_bytes()) {
                return Err(RecordError::Invalid);
            }
        } else if matches!(&self.published_source, Some(PublishedSourceExpectation::UserData { .. }))
            || self.source.as_ref().is_some_and(|source| source.domain == "component.user_data") {
            return Err(RecordError::Invalid);
        }
        let selection = &self.selection;
        selection.parent.validate().map_err(|_| RecordError::Invalid)?;
        selection.private_directory.validate().map_err(|_| RecordError::Invalid)?;
        selection.staging.validate().map_err(|_| RecordError::Invalid)?;
        if !selection.parent.same_volume(&selection.private_directory)
            || !selection.parent.same_volume(&selection.staging)
            || selection.parent_path_native.is_empty() || selection.parent_path_native.len() > 32767
            || selection.parent_path_native.contains(&0)
            || !private_name(&selection.private_directory_name) || !private_name(&selection.staging_name)
            || !valid_file_name(&selection.file_name) {
            return Err(RecordError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Event {
    Prepared { preparation: Preparation },
    EnqueueIntent { request: TransferEnqueueRequest },
    Bound { descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext,
        #[serde(default)] userdata_prepared_fingerprint: Option<String> },
    UserDataMissing { request_fingerprint: String },
    Verified { chunk: VerifiedTransferChunk },
    CommitIntent { sha256: String },
    Accepted { acceptance: TransferReceiverCommitAcceptance },
    PublicationSecurityRequired,
    Dispatch,
    PublicationSecurityApplied { entity: Entity, parent: Entity,
        dacl_sha256: [u8; 32], parent_dacl_sha256: [u8; 32] },
    Receipt { receipt: TransferCommitReceipt, entity: Entity },
    HostConfirmed,
    RetireIntent { disconnected_since: u64, decided_at: u64 },
    Retired,
}

#[derive(Default)]
pub(super) struct Recovery {
    pub preparation: Option<Preparation>,
    pub enqueue_request: Option<TransferEnqueueRequest>,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub context: Option<AuthenticatedTransferContext>,
    pub userdata_prepared_fingerprint: Option<String>,
    pub userdata_missing: Option<String>,
    pub chunks: BTreeMap<u64, VerifiedTransferChunk>,
    pub commit_sha256: Option<String>,
    pub acceptance: Option<TransferReceiverCommitAcceptance>,
    pub publication_security_required: bool,
    pub dispatched: bool,
    pub publication_security_applied: bool,
    pub receipt: Option<TransferCommitReceipt>,
    pub confirmed: bool,
    pub retirement_dispatched: bool,
    pub retired: bool,
}

impl Recovery {
    /// The caller must supply the original current authenticated control reply,
    /// never renderer JSON. This checks its exact durable local counterpart.
    pub(super) fn confirm_response(&self, response: &TransferManagementResponse) -> Result<(), RecordError> {
        let descriptor = self.descriptor.as_ref().ok_or(RecordError::Invalid)?;
        let local = self.receipt.as_ref().ok_or(RecordError::Invalid)?;
        match response {
            TransferManagementResponse::Task { task, receipt: Some(receipt), acceptance }
                if task.state == UnifiedTransferState::Completed && task.identity == descriptor.identity
                    && task.direction == descriptor.direction && task.total_bytes == descriptor.total_bytes
                    && receipt == local && acceptance.as_ref().is_none_or(|value| Some(value) == self.acceptance.as_ref()) => Ok(()),
            _ => Err(RecordError::Invalid),
        }
    }

    /// This validates local continuity only. Authenticated Host response and
    /// exact native entity/readback validation remain mandatory at the caller.
    pub(super) fn validate(&self, event: &Event) -> Result<(), RecordError> {
        if self.retired || self.confirmed || self.userdata_missing.is_some() { return Err(RecordError::Invalid); }
        let invalid = || RecordError::Invalid;
        if let Event::Prepared { preparation } = event {
            if self.preparation.is_some() { return Err(invalid()); }
            return preparation.validate();
        }
        let prepared = self.preparation.as_ref().ok_or_else(invalid)?;
        if self.retirement_dispatched && !matches!(event, Event::Retired) { return Err(invalid()); }
        match event {
            Event::Prepared { .. } => Err(invalid()),
            Event::EnqueueIntent { request } => {
                request.validate().map_err(|_| invalid())?;
                if self.enqueue_request.is_some() || self.descriptor.is_some()
                    || request.operation_id != prepared.operation_id { return Err(invalid()); }
                let receiver = match &request.resource {
                    TransferResourceRequest::FileDownload { entry_ref, expected_revision, receiver }
                        if prepared.published_source.as_ref().is_some_and(|expected| expected.matches_request(request))
                            || prepared.source.as_ref().is_some_and(|source| source.domain == "system.local_file_manager"
                                && entry_ref == &source.object_id && expected_revision == &source.version) => receiver,
                    TransferResourceRequest::AppearanceDownload { member_id, version, asset_id, receiver }
                        if prepared.source.as_ref().is_some_and(|source| source.domain == "pixel.appearance") => {
                        use sha2::Digest;
                        let encoded = serde_json::to_vec(&(&prepared.source_id, member_id, version, asset_id))
                            .map_err(|_| invalid())?;
                        let object_id = format!("{:x}", sha2::Sha256::digest(encoded));
                        if prepared.source.as_ref().is_none_or(|source| object_id != source.object_id) { return Err(invalid()); }
                        receiver
                    }
                    TransferResourceRequest::ComponentUserDataDownload { receiver, .. }
                        if matches!(prepared.purpose, DestinationPurpose::PrivateUserDataResult { .. })
                            && prepared.published_source.as_ref().is_some_and(|expected| expected.matches_request(request)) => receiver,
                    _ => return Err(invalid()),
                };
                if receiver != &prepared.receiver { return Err(invalid()); }
                if let (Some(source), Some(total_bytes)) = (&prepared.source, prepared.total_bytes) {
                    let declared = UnifiedTransferDescriptor {
                    identity: UnifiedTransferIdentity { protocol_version: 1, source_id: prepared.source_id.clone(),
                        transfer_id: prepared.record_id.clone(), idempotency_key: prepared.operation_id.clone() },
                    direction: TransferDirection::Download, source: source.clone(), sink: receiver.destination.clone(),
                    total_bytes, chunk_bytes: request.chunk_bytes,
                    checksum_algorithm: yichen_contracts::TransferChecksumAlgorithm::Sha256,
                    expected_sha256: prepared.expected_sha256.clone(),
                    };
                    yichen_transfer::validate_descriptor_limits(&declared, CoreLimits::default()).map_err(limit_error)
                } else {
                    let maximum = prepared.published_source.as_ref().ok_or_else(invalid)?.max_bytes();
                    let limits = CoreLimits::default();
                    if request.chunk_bytes > limits.max_chunk_bytes || maximum > limits.max_object_bytes
                        || maximum.div_ceil(u64::from(request.chunk_bytes)) > u64::from(limits.max_chunks) {
                        Err(RecordError::Limited)
                    } else { Ok(()) }
                }
            }
            Event::Bound { descriptor, context, userdata_prepared_fingerprint } => {
                yichen_transfer::validate_descriptor_limits(descriptor, CoreLimits::default())
                    .map_err(limit_error)?;
                context.validate().map_err(|_| invalid())?;
                if descriptor.direction != TransferDirection::Download
                    || descriptor.identity.source_id != prepared.source_id
                    || descriptor.identity.idempotency_key != prepared.operation_id
                    || prepared.source.as_ref().is_some_and(|source| source != &descriptor.source)
                    || prepared.published_source.as_ref().is_some_and(|expected| !expected.matches_source(&descriptor.source,
                        descriptor.total_bytes, descriptor.expected_sha256.as_deref()))
                    || descriptor.sink != prepared.receiver.destination
                    || prepared.total_bytes.is_some_and(|bytes| descriptor.total_bytes != bytes) || context.source_id != prepared.source_id
                    || (prepared.source.is_some() || !matches!(&prepared.published_source,
                        Some(PublishedSourceExpectation::UserData { .. })))
                        && descriptor.expected_sha256 != prepared.expected_sha256
                    || self.enqueue_request.as_ref().is_some_and(|request| request.chunk_bytes != descriptor.chunk_bytes)
                    || context.actor != prepared.actor || self.commit_sha256.is_some()
                    || self.descriptor.is_some() {
                    return Err(invalid());
                }
                if matches!(prepared.purpose, DestinationPurpose::PrivateUserDataResult { .. }) {
                    if userdata_prepared_fingerprint.as_ref().is_none_or(|fp| !hex64(fp))
                        || self.enqueue_request.is_none() { return Err(invalid()); }
                } else if userdata_prepared_fingerprint.is_some() { return Err(invalid()); }
                Ok(())
            }
            Event::UserDataMissing { request_fingerprint } => {
                let request = self.enqueue_request.as_ref().ok_or_else(invalid)?;
                if !matches!(prepared.purpose, DestinationPurpose::PrivateUserDataResult {
                    operation: ComponentUserDataDownloadOperation::Read, .. })
                    || !matches!(&prepared.published_source, Some(PublishedSourceExpectation::UserData {
                        operation: ComponentUserDataDownloadOperation::Read, .. }))
                    || self.descriptor.is_some() || self.context.is_some() || !self.chunks.is_empty()
                    || self.commit_sha256.is_some() || self.acceptance.is_some() || self.dispatched || self.receipt.is_some()
                    || request.fingerprint().map_err(|_| invalid())? != *request_fingerprint {
                    return Err(invalid());
                }
                Ok(())
            }
            Event::Verified { chunk } => {
                let descriptor = self.descriptor.as_ref().ok_or_else(invalid)?;
                if self.commit_sha256.is_some() || !hex64(&chunk.sha256)
                    || descriptor.chunk_length(chunk.offset).ok() != Some(chunk.length)
                    || self.chunks.len() >= CoreLimits::default().max_chunks as usize
                    || self.chunks.contains_key(&chunk.offset) { return Err(invalid()); }
                Ok(())
            }
            Event::CommitIntent { sha256 } => {
                let descriptor = self.descriptor.as_ref().ok_or_else(invalid)?;
                if self.commit_sha256.is_some() || !hex64(sha256)
                    || descriptor.expected_sha256.as_ref().is_some_and(|value| value != sha256) {
                    return Err(invalid());
                }
                let mut end = 0u64;
                for chunk in self.chunks.values() {
                    if chunk.offset != end { return Err(invalid()); }
                    end = end.checked_add(u64::from(chunk.length)).ok_or_else(invalid)?;
                }
                if end != descriptor.total_bytes { return Err(invalid()); }
                Ok(())
            }
            Event::Accepted { acceptance } => {
                acceptance.validate().map_err(|_| invalid())?;
                if self.acceptance.is_some() || self.dispatched
                    || self.commit_sha256.as_ref() != Some(&acceptance.claims.sha256)
                    || self.descriptor.as_ref() != Some(&acceptance.claims.descriptor)
                    || acceptance.claims.context.source_id != prepared.source_id
                    || acceptance.claims.context.actor != prepared.actor
                    || acceptance.claims.receiver != prepared.receiver { return Err(invalid()); }
                Ok(())
            }
            Event::Dispatch => {
                if self.acceptance.is_none() || self.dispatched || self.receipt.is_some() { return Err(invalid()); }
                Ok(())
            }
            Event::PublicationSecurityRequired => {
                if !matches!(prepared.purpose, DestinationPurpose::UserSelected)
                    || self.acceptance.is_none() || self.dispatched || self.receipt.is_some()
                    || self.publication_security_required { return Err(invalid()); }
                Ok(())
            }
            Event::PublicationSecurityApplied { entity, parent, dacl_sha256, parent_dacl_sha256 } => {
                if !self.publication_security_required || !self.dispatched || self.receipt.is_some()
                    || self.publication_security_applied || entity != &prepared.selection.staging
                    || parent != &prepared.selection.parent || *dacl_sha256 == [0; 32]
                    || *parent_dacl_sha256 == [0; 32] { return Err(invalid()); }
                Ok(())
            }
            Event::Receipt { receipt, entity } => {
                let descriptor = self.descriptor.as_ref().ok_or_else(invalid)?;
                receipt.validate().map_err(|_| invalid())?;
                if !self.dispatched || self.receipt.is_some() || entity != &prepared.selection.staging
                    || (self.publication_security_required && !self.publication_security_applied)
                    || receipt.identity != descriptor.identity || receipt.object.domain != descriptor.sink.domain
                    || receipt.object.object_id != descriptor.sink.object_id
                    || receipt.object.binding_generation != descriptor.sink.binding_generation
                    || receipt.storage_owner != prepared.receiver.storage_owner || receipt.actor != prepared.actor
                    || receipt.receipt_id != prepared.operation_id
                    || Some(receipt.size_bytes) != prepared.total_bytes || Some(&receipt.sha256) != self.commit_sha256.as_ref() {
                    return Err(invalid());
                }
                Ok(())
            }
            Event::HostConfirmed => if self.receipt.is_some() { Ok(()) } else { Err(invalid()) },
            Event::RetireIntent { disconnected_since, decided_at } => {
                if self.commit_sha256.is_some() || self.acceptance.is_some() || self.dispatched
                    || *disconnected_since == 0 || decided_at < disconnected_since
                    || decided_at - disconnected_since < 12 * 60 * 60 * 1000 { return Err(invalid()); }
                Ok(())
            }
            Event::Retired => if self.retirement_dispatched { Ok(()) } else { Err(invalid()) },
        }
    }

    pub(super) fn apply(&mut self, event: Event) -> Result<(), RecordError> {
        self.validate(&event)?;
        match event {
            Event::Prepared { preparation } => self.preparation = Some(preparation),
            Event::EnqueueIntent { request } => self.enqueue_request = Some(request),
            Event::Bound { descriptor, context, userdata_prepared_fingerprint } => {
                let prepared = self.preparation.as_mut().ok_or(RecordError::Invalid)?;
                prepared.source = Some(descriptor.source.clone());
                prepared.total_bytes = Some(descriptor.total_bytes);
                prepared.expected_sha256 = descriptor.expected_sha256.clone();
                self.descriptor = Some(descriptor); self.context = Some(context);
                self.userdata_prepared_fingerprint = userdata_prepared_fingerprint;
            }
            Event::UserDataMissing { request_fingerprint } => self.userdata_missing = Some(request_fingerprint),
            Event::Verified { chunk } => { self.chunks.insert(chunk.offset, chunk); }
            Event::CommitIntent { sha256 } => self.commit_sha256 = Some(sha256),
            Event::Accepted { acceptance } => self.acceptance = Some(acceptance),
            Event::PublicationSecurityRequired => self.publication_security_required = true,
            Event::Dispatch => self.dispatched = true,
            Event::PublicationSecurityApplied { .. } => self.publication_security_applied = true,
            Event::Receipt { receipt, .. } => self.receipt = Some(receipt),
            Event::HostConfirmed => self.confirmed = true,
            Event::RetireIntent { .. } => self.retirement_dispatched = true,
            Event::Retired => self.retired = true,
        }
        Ok(())
    }

    pub(super) fn retirement_allowed(&self) -> bool {
        !self.retired && !self.retirement_dispatched && self.userdata_missing.is_none() && self.commit_sha256.is_none()
            && self.acceptance.is_none() && !self.dispatched && self.receipt.is_none()
    }
}

#[cfg(test)]
#[path = "publication_security_tests.rs"]
mod publication_security_tests;

fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn limit_error(error: yichen_transfer::core::CoreError) -> RecordError {
    match error {
        yichen_transfer::core::CoreError::LimitExceeded => RecordError::Limited,
        _ => RecordError::Invalid,
    }
}
fn private_name(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
        && value != "." && value != ".."
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn valid_file_name(value: &str) -> bool {
    !value.is_empty() && value.encode_utf16().count() <= 255
        && !value.chars().any(|c| c <= '\u{1f}' || "<>:\"/\\|?*".contains(c))
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn valid_file_name(value: &str) -> bool {
    super::platform::validate_new_name(value).is_ok()
}
