//! Rust-only connection to the original receiver. The cache consumer supplies
//! current appearance describe/manifest authority, never renderer metadata.
use std::{sync::{Arc, Mutex, Weak}, time::{Duration, Instant}};

use yichen_contracts::{RemoteAuthenticatedSession, TransferCommitReceipt, TransferEnqueueRequest,
    TransferObjectRef, TransferResourceRequest};
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, state::{ConnectionStatus, Core, Scope}};
use super::{client_picker::choice_scope, completed::{CompletedBody, CompletedExpectation},
    download_driver::{DownloadCompletion, DownloadDriver}, picker::HeldDestination,
    preparation::{ReceiverRequest, prepare_held, resume_original}, record::ResumeOwner, platform::{NativeFileConfig, NativeFiles}};

/// These fields must come from the existing native appearance metadata read.
/// This is not a serialized request or an independent permission grant.
pub(crate) struct AppearanceReceive<'a> {
    pub operation_id: &'a str,
    pub cache_object_id: &'a str,
    pub source: &'a TransferObjectRef,
    pub total_bytes: u64,
    pub sha256: &'a str,
    pub target_member_id: &'a str,
    pub publication_version: &'a str,
    pub asset_id: &'a str,
}

pub(crate) struct CompletedCacheRequest<'a> {
    pub record_id: &'a str,
    pub receipt: &'a TransferCommitReceipt,
    pub entity_fingerprint: &'a str,
    pub source: &'a TransferObjectRef,
    pub total_bytes: u64,
    pub sha256: &'a str,
}

pub(crate) struct NativeCacheReceipt {
    pub record_id: String,
    pub receipt: TransferCommitReceipt,
    pub entity_fingerprint: String,
    pub resources_draining: bool,
}

/// Holding this port retains no Core, worker, file capability or work permit.
/// Account/source/session changes invalidate it, not rebind it to another user.
pub(crate) struct NativeCacheFiles {
    core: Weak<Core>,
    scope: Scope,
    session: RemoteAuthenticatedSession,
    config: NativeFileConfig,
    manifest: Mutex<super::cache_manifest::ManifestAccess>,
}

impl RemoteClient {
    pub(crate) fn native_cache_files(&self, selection: &SourceSelection, config: NativeFileConfig)
        -> Result<NativeCacheFiles, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let session = self.authenticated_session_until(&scope, None, Some(Instant::now() + Duration::from_secs(15)))?;
        self.check_transfer_session(&scope, &session)?;
        choice_scope(&scope, &session)?;
        Ok(NativeCacheFiles { core: std::sync::Arc::downgrade(&self.core), scope, session, config,
            manifest: Mutex::default() })
    }
}

impl NativeCacheFiles {
    pub(crate) fn storage_owner(&self) -> &str { self.scope.material.identity.identity().person_id().as_str() }

    pub(crate) fn load_cache_manifest(&self) -> Result<Option<Vec<u8>>, ClientError> {
        self.with_manifest(|access, native| access.load(native, self.storage_owner()))
    }

    pub(crate) fn replace_cache_manifest(&self, bytes: &[u8]) -> Result<(), ClientError> {
        self.with_manifest(|access, native| access.replace(native, self.storage_owner(), bytes))
    }

    fn with_manifest<T>(&self, operation: impl FnOnce(&mut super::cache_manifest::ManifestAccess,
        &NativeFiles) -> Result<T, super::journal::RecordError>) -> Result<T, ClientError> {
        let client = self.current()?;
        let _work = client.admit()?;
        let mut access = self.manifest.try_lock().map_err(|_| "transfer.conflict")?;
        let native = client.core.native_file_owner.acquire(&client.core.root, self.config.clone())
            .map_err(|_| "transfer.storage_unavailable")?;
        let result = operation(&mut access, &native).map_err(|error| match error {
            super::journal::RecordError::Limited => ClientError::from("transfer.limited"),
            super::journal::RecordError::Invalid => ClientError::from("transfer.invalid"),
            super::journal::RecordError::Unavailable => ClientError::from("transfer.storage_unavailable"),
            super::journal::RecordError::Quarantined => ClientError::from("transfer.conflict"),
        })?;
        if let Err(error) = self.current() {
            *access = super::cache_manifest::ManifestAccess::Failed;
            return Err(error);
        }
        Ok(result)
    }

    /// `recover_original` is true for every resumed/persisted cache intent.
    /// False is allowed only in the same native call that admitted a fresh miss;
    /// it is never inferred from a missing file, transport error or bad manifest.
    pub(crate) fn receive_appearance(&self, request: AppearanceReceive<'_>, recover_original: bool,
        explicit_resume: bool) -> Result<NativeCacheReceipt, ClientError> {
        let client = self.current()?;
        let bulk = client.core.native_file_owner.begin_bulk()?;
        let work = client.admit()?;
        let actor = choice_scope(&self.scope, &self.session)?.actor;
        let native = client.core.native_file_owner.acquire(&client.core.root, self.config.clone())
            .map_err(|_| "transfer.storage_unavailable")?;
        let receive = ReceiverRequest { source_id: &self.scope.workspace_id, actor: &actor,
            storage_owner: self.storage_owner(), operation_id: request.operation_id, source: Some(request.source),
            published_source: None, total_bytes: Some(request.total_bytes), expected_sha256: Some(request.sha256) };
        let prepared = if recover_original {
            resume_original(&native, receive)
        } else {
            let destination = HeldDestination::private_cache(&native, self.storage_owner(), request.cache_object_id)
                .map_err(|_| "transfer.storage_unavailable")?;
            prepare_held(&native, receive, destination)
        }.map_err(super::download_driver::core_error)?;
        if !matches!(&prepared.preparation().purpose, super::recovery::DestinationPurpose::PrivateAppearanceCache { cache_object_id }
            if cache_object_id == request.cache_object_id) { return Err("transfer.conflict".into()); }
        let chunk_bytes = match &prepared.facts().enqueue_request {
            Some(original) => original.chunk_bytes,
            None => yichen_transfer::select_new_transfer_chunk_bytes(request.total_bytes, Default::default())
                .map_err(super::download_driver::core_error)?,
        };
        let enqueue = TransferEnqueueRequest { operation_id: request.operation_id.into(),
            resource: TransferResourceRequest::AppearanceDownload { member_id: request.target_member_id.into(),
                version: request.publication_version.into(), asset_id: request.asset_id.into(),
                receiver: prepared.preparation().receiver.clone() }, chunk_bytes };
        self.current()?;
        let result = DownloadDriver::new(client, self.scope.clone(), self.session.clone(), work, bulk)
            .run(prepared, Some(enqueue), explicit_resume, &native);
        let DownloadCompletion::PrivateCache { record_id, receipt, entity_fingerprint } = result.outcome?
            else { return Err("transfer.conflict".into()); };
        self.current()?;
        Ok(NativeCacheReceipt { record_id, receipt, entity_fingerprint, resources_draining: result.resources_draining })
    }

    pub(crate) fn inspect(&self, request: CompletedCacheRequest<'_>) -> Result<(), ClientError> {
        self.with_owned_completed(request, |body| body.inspect())
    }

    pub(crate) fn read_range(&self, request: CompletedCacheRequest<'_>, offset: u64, max_bytes: u32)
        -> Result<Vec<u8>, ClientError> {
        if max_bytes == 0 || max_bytes > 1_048_576 || offset > request.total_bytes { return Err("transfer.limited".into()); }
        let length = (request.total_bytes - offset).min(u64::from(max_bytes)) as u32;
        self.with_completed(request, |body| {
            if length == 0 { body.inspect()?; Ok(Vec::new()) } else { body.read_range(offset, length) }
        })
    }

    pub(crate) fn remove_owned(&self, request: CompletedCacheRequest<'_>) -> Result<(), ClientError> {
        self.with_owned_completed(request, CompletedBody::remove_owned)
    }

    /// Inspect/retire this person's exact private cache entity even when its
    /// old source is offline. This never returns bytes or establishes display
    /// readability; read_range keeps its current source/session guard below.
    fn with_owned_completed<T>(&self, request: CompletedCacheRequest<'_>,
        operation: impl FnOnce(CompletedBody) -> Result<T, yichen_transfer::core::CoreError>)
        -> Result<T, ClientError> {
        let client = self.current_storage_owner()?;
        let _work = client.admit()?;
        let owner = owned_cache_record_owner(&request, self.storage_owner())?;
        let native = client.core.native_file_owner.acquire(&client.core.root, self.config.clone())
            .map_err(|_| "transfer.storage_unavailable")?;
        let body = CompletedBody::open(&native, owner, request.receipt, request.entity_fingerprint,
            CompletedExpectation { source: request.source, total_bytes: request.total_bytes, sha256: request.sha256 })
            .map_err(super::download_driver::core_error)?;
        self.current_storage_owner()?;
        let result = operation(body).map_err(super::download_driver::core_error)?;
        self.current_storage_owner()?;
        Ok(result)
    }

    fn current_storage_owner(&self) -> Result<RemoteClient, ClientError> {
        let client = RemoteClient { core: self.core.upgrade().ok_or("client.stopped")? };
        let inner = client.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped || inner.epoch != self.scope.epoch
            || !inner.identity.as_ref().is_some_and(|material| Arc::ptr_eq(material, &self.scope.material)) {
            return Err("remote.request_context_changed".into());
        }
        drop(inner);
        Ok(client)
    }

    fn with_completed<T>(&self, request: CompletedCacheRequest<'_>, operation: impl FnOnce(CompletedBody)
        -> Result<T, yichen_transfer::core::CoreError>) -> Result<T, ClientError> {
        let client = self.current()?;
        let _work = client.admit()?;
        let actor = choice_scope(&self.scope, &self.session)?.actor;
        let native = client.core.native_file_owner.acquire(&client.core.root, self.config.clone())
            .map_err(|_| "transfer.storage_unavailable")?;
        let body = CompletedBody::open(&native, ResumeOwner { record_id: request.record_id,
            source_id: &self.scope.workspace_id, actor: &actor, storage_owner: self.storage_owner() },
            request.receipt, request.entity_fingerprint, CompletedExpectation { source: request.source,
                total_bytes: request.total_bytes, sha256: request.sha256 }).map_err(super::download_driver::core_error)?;
        let result = operation(body).map_err(super::download_driver::core_error)?;
        self.current()?;
        Ok(result)
    }

    fn current(&self) -> Result<RemoteClient, ClientError> {
        let client = RemoteClient { core: self.core.upgrade().ok_or("client.stopped")? };
        client.check_transfer_session(&self.scope, &self.session)?;
        {
            let inner = client.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            RemoteClient::check_locked(&inner, &self.scope)?;
            if inner.sources.get(&self.scope.workspace_id).is_none_or(|source| source.status != ConnectionStatus::Connected) {
                return Err("client.source_disconnected".into());
            }
        }
        Ok(client)
    }
}

fn owned_cache_record_owner<'a>(request: &CompletedCacheRequest<'a>, storage_owner: &'a str)
    -> Result<ResumeOwner<'a>, ClientError> {
    request.receipt.validate().map_err(|_| "transfer.conflict")?;
    request.source.validate().map_err(|_| "transfer.conflict")?;
    if request.source.domain != "pixel.appearance"
        || request.total_bytes == 0 || request.total_bytes > crate::received_cache::APPEARANCE_ASSET_MAX_BYTES
        || request.receipt.storage_owner != storage_owner
        || request.receipt.size_bytes != request.total_bytes || request.receipt.sha256 != request.sha256
        || request.source.version != request.sha256
        || !matches!(request.receipt.actor, yichen_contracts::TransferActor::ServerMember { .. }) {
        return Err("transfer.conflict".into());
    }
    // Source/actor are historical recovery facts, not new remote authority.
    // The held original record must match them and the entire actual receipt.
    Ok(ResumeOwner { record_id: request.record_id, source_id: &request.receipt.identity.source_id,
        actor: &request.receipt.actor, storage_owner })
}

#[cfg(test)]
#[path = "cache_port_tests.rs"]
mod tests;
