//! A bounded original-upload locator on the existing maintenance page.
//! No task state, pending queue, renderer path or automatic new Enqueue.
use std::{sync::Arc, time::Instant};

use yichen_contracts::TransferActor;
use yichen_interconnect::client::ClientError;
use yichen_transfer::core::CoreError;

use crate::{FeedbackStage, RemoteClient, state::{ConnectionStatus, NativeWork, Scope},
    workspace_file_transfer::WorkspaceFileTransferOperation};
use super::{platform::{NativeFiles, NativeError}, workspace_port::{self, source_checkpoint::{UploadFacts, UploadPreparation, UploadRecord}}};

const PAGE_ITEMS: usize = 8;

pub(super) struct OriginalUploadResume { preparation: UploadPreparation }
pub(super) struct UploadPageReport {
    pub next_skip: Option<usize>,
    pub resume: Option<OriginalUploadResume>,
}

pub(super) fn resumable_preparation<'a>(facts: &'a UploadFacts, person: &str, device: &str) -> Option<&'a UploadPreparation> {
    let prepared = facts.preparation.as_ref()?;
    if prepared.owner.storage_owner != person
        || !matches!(&prepared.owner.actor, TransferActor::ServerMember { device_id, .. } if device_id == device)
        || !facts.dispatched || facts.receipt.is_some() { return None; }
    Some(prepared)
}

impl RemoteClient {
    fn original_upload_scope(&self, prepared: &UploadPreparation) -> Result<Scope, ClientError> {
        let scope = self.scope(&prepared.owner.source_id)?;
        let inner = self.core.inner.try_lock().map_err(|_| "remote.control_busy")?;
        Self::check_locked(&inner, &scope)?;
        let source = inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
        let TransferActor::ServerMember { member_id, device_id } = &prepared.owner.actor
            else { return Err("remote.request_context_changed".into()); };
        if source.status != ConnectionStatus::Connected { return Err("transfer.source_unavailable".into()); }
        if source.record.license.claims.server_id != prepared.owner.server_id
            || source.record.member_card.as_ref().is_none_or(|card| card.claims.member_id != *member_id)
            || scope.material.identity.identity().person_id().as_str() != prepared.owner.storage_owner
            || scope.material.device.license().device_id().as_str() != device_id {
            return Err("remote.request_context_changed".into());
        }
        Ok(scope)
    }

    pub(super) fn maintain_original_uploads(&self, native: &NativeFiles, skip: usize)
        -> Result<UploadPageReport, CoreError> {
        let (person, device) = {
            let inner = self.core.inner.try_lock().map_err(|_| CoreError::Conflict)?;
            if inner.stopped { return Err(CoreError::Revoked); }
            let material = inner.identity.as_ref().ok_or(CoreError::Revoked)?;
            (material.identity.identity().person_id().as_str().to_owned(),
                material.device.license().device_id().as_str().to_owned())
        };
        let (records, next_skip) = native.upload_source_page(skip, PAGE_ITEMS).map_err(|_| CoreError::StorageUnavailable)?;
        let mut report = UploadPageReport { next_skip, resume: None };
        for (after, id) in records {
            let started = Instant::now();
            let result = (|| -> Result<Option<OriginalUploadResume>, ClientError> {
                // The exact native operation lease prevents a page read from
                // racing a writer or an actual retained binary tail.
                let _operation = match native.admit_operation(&id) {
                    Ok(operation) => operation,
                    Err(NativeError::Conflict | NativeError::LimitExceeded) => return Ok(None),
                    Err(_) => return Err("transfer.storage_unavailable".into()),
                };
                let storage = native.upload_source_record(&id, false).map_err(|_| "transfer.storage_unavailable")?;
                let record = UploadRecord::inspect(storage).map_err(|_| "transfer.effect_uncertain")?;
                let facts = record.facts();
                let prepared = facts.preparation.as_ref().ok_or("transfer.effect_uncertain")?;
                if prepared.record_id != id { return Err("transfer.effect_uncertain".into()); }
                if resumable_preparation(facts, &person, &device).is_none() { return Ok(None); }
                self.original_upload_scope(prepared)?;
                Ok(Some(OriginalUploadResume { preparation: prepared.clone() }))
            })();
            match result {
                Ok(Some(candidate)) => {
                    report.next_skip = Some(after);
                    report.resume = Some(candidate);
                    break;
                }
                Ok(None) => {},
                Err(error) => self.core.diagnostics.record(FeedbackStage::Transfer, Err(error.code()),
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64),
            }
        }
        Ok(report)
    }

    pub(super) fn resume_original_upload(&self, native: Arc<NativeFiles>, candidate: OriginalUploadResume,
        work: NativeWork) {
        let started = Instant::now();
        let result = (|| {
            let scope = self.original_upload_scope(&candidate.preparation)?;
            let request = candidate.preparation.workspace_request;
            let choice = workspace_port::capture_upload(self, &scope, &request)?;
            let operation = WorkspaceFileTransferOperation { scope, work, bulk: None, choice };
            workspace_port::resume_upload(self, operation, request, native)
        })();
        self.core.diagnostics.record(FeedbackStage::Transfer, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
    }
}
