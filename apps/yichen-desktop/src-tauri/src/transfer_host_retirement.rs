//! Terminal canonical facts authorize only retirement of the original domain
//! cache. They do not grant a revoked member file access or imply success.
use super::*;
use crate::pixel_ai_appearance_cache::AppearanceExpiredTaskEvidence;
use yichen_local_files::{HostExpiredReceiverEvidence, ReceiverRetirementBinding,
    ReceiverRetirementEvidence, UnfinishedReceiverRetirementAuthority};
use yichen_transfer::CanonicalTransferTerminalReason;

pub(super) fn retirement_pending(task: &CanonicalTransferTask) -> bool {
    task.progress.state == UnifiedTransferState::Failed
        && task.terminal_reason == Some(CanonicalTransferTerminalReason::DisconnectedExpired)
        && task.receiver_acceptance.is_none() && task.receipt.is_none()
        && task.cache_retired_at_unix_ms.is_none()
}

impl HostTransferRuntime {
    fn with_expired_original<T>(&self, expected: &CanonicalTransferTask,
        decision: impl FnOnce(&CanonicalTransferTask) -> Result<T, CoreError>) -> Result<T, CoreError> {
        self.check_scope()?;
        let handle = match self.handle(&expected.descriptor.identity) {
            Ok(handle) => Some(handle),
            Err(CoreError::SourceUnavailable) => None,
            Err(error) => return Err(error),
        };
        let mut idle = handle.as_ref().map(|handle| handle.ranges.try_idle()?.ok_or(CoreError::Conflict)).transpose()?;
        let mut hosted = handle.as_ref().map(|handle| handle.try_lock().map_err(|_| CoreError::Conflict)).transpose()?;
        if hosted.as_ref().is_some_and(|hosted| hosted.finish_running) { return Err(CoreError::Conflict); }
        let current = self.journal.canonical_task(&expected.descriptor.identity)?.ok_or(CoreError::Conflict)?;
        if !retirement_pending(&current) || current.revision != expected.revision
            || current.actor != expected.actor || current.descriptor != expected.descriptor
            || current.staging_id != expected.staging_id || current.request_sha256 != expected.request_sha256 {
            return Err(CoreError::Conflict);
        }
        if let Some(idle) = &mut idle { idle.retire(); }
        if let Some(hosted) = &mut hosted { lifecycle::release_returned_io(hosted); }
        // Lock order: original range idle -> HostedTask -> canonical read ->
        // domain metadata only. Native/FIFO work is outside this callback.
        self.check_scope()?;
        decision(&current)
    }

    pub(super) fn retire_expired_cache(&self, task: &CanonicalTransferTask, now: u64) -> Result<(), CoreError> {
        if !retirement_pending(task) { return Ok(()); }
        if task.descriptor.direction == TransferDirection::Download {
            // A Host download has a source, never an owned receive file to
            // delete. Its offline receiver retires its own preparation.
            self.with_expired_original(task, |_| Ok(()))?;
        } else {
            match task.descriptor.sink.domain.as_str() {
                "system.local_file_manager" => {
                    let domain = captured_owner_domain(&self.app, &self.scope).map_err(file_error)?;
                    let authority = ExpiredFileReceiver { runtime: self, task };
                    let result = domain.manager.retire_unfinished_receiver(&domain.actor,
                        &task.descriptor.identity.idempotency_key, &task.staging_id, &authority, now).map_err(file_error)?;
                    if result.state != DownloadPreparationState::Retired
                        || result.receipt.as_ref().is_none_or(|receipt| receipt.state != LocalFileEffectState::Applied) {
                        return Err(CoreError::EffectUncertain);
                    }
                }
                "pixel.appearance" => {
                    let cache = crate::server_pixel_room_appearance::cache_for_profile(&self.scope.profile)
                        .map_err(|_| CoreError::StorageUnavailable)?;
                    self.with_expired_original(task, |current| {
                        let evidence = AppearanceExpiredTaskEvidence::from_trusted_expired_task(current)?;
                        cache.retire_expired_appearance_upload(&evidence, &self.scope.native.device_id,
                            &self.scope.native.personal_workspace_id, now)?;
                        Ok(())
                    })?;
                }
                "component.file_asset" => {
                    self.with_expired_original(task, |current| {
                        crate::remote_component_file_assets::retire_expired_receiver(&self.app, &self.scope, current)
                    })?;
                }
                COMPONENT_USER_DATA_TRANSFER_DOMAIN => {
                    self.with_expired_original(task, |current| {
                        crate::component_user_data::bulk::native::retire_original_atomic_replace_receiver(
                            &self.app, &self.scope, current)
                    })?;
                }
                _ => return Err(CoreError::SourceUnavailable),
            }
        }
        self.check_scope()?;
        self.journal.mark_canonical_cache_retired(&task.descriptor.identity, task.revision, now)?;
        Ok(())
    }
}

struct ExpiredFileReceiver<'a> { runtime: &'a HostTransferRuntime, task: &'a CanonicalTransferTask }
impl UnfinishedReceiverRetirementAuthority for ExpiredFileReceiver<'_> {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        self.runtime.with_expired_original(self.task, |current| {
            let source = expected.upload_source.as_ref().ok_or(CoreError::Conflict)?;
            if expected.download_source.is_some() || expected.descriptor.as_ref() != Some(&current.descriptor)
                || expected.original_operation_id != current.descriptor.identity.idempotency_key
                || expected.staging_id != current.staging_id || source.identity != current.descriptor.identity
                || source.actor != current.actor || source.request_sha256 != current.request_sha256 {
                return Err(CoreError::Conflict);
            }
            let evidence = HostExpiredReceiverEvidence::from_trusted_expired_task(current.descriptor.clone(),
                current.actor.clone(), current.staging_id.clone(), current.request_sha256.clone(), current.revision,
                current.disconnected_at_unix_ms.ok_or(CoreError::Conflict)?, current.last_activity_at_unix_ms)
                .map_err(file_error)?;
            decision(&ReceiverRetirementEvidence::HostUpload(evidence)).map_err(file_error)
        }).map_err(retirement_file_error)
    }
}

fn retirement_file_error(error: CoreError) -> FileError {
    match error {
        CoreError::AuthorizationDenied | CoreError::Revoked => FileError::Denied,
        CoreError::Conflict | CoreError::Expired | CoreError::InvalidState => FileError::Conflict,
        CoreError::Integrity | CoreError::ReceiptMismatch => FileError::StorageIntegrity,
        CoreError::InvalidContract | CoreError::UnsupportedVersion => FileError::InvalidRequest,
        CoreError::LimitExceeded => FileError::LimitExceeded,
        CoreError::SourceUnavailable => FileError::Unavailable,
        CoreError::StorageUnavailable => FileError::StorageUnavailable,
        CoreError::EffectUncertain => FileError::EffectUncertain,
    }
}
