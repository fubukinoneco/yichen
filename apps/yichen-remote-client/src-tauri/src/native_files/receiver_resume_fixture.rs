//! Feature-only observations and one exact-op stop in the actual native driver.
//! Authentication, descriptors and effect facts remain original. The explicit
//! byte-fault method is confined to an unfinished owned stage in the fixture.
use std::{path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicU64, AtomicUsize, Ordering}}};

use yichen_contracts::{TransferActor, UnifiedTransferIdentity, canonical_transfer_identity};
use yichen_interconnect::client::{ClientError, unix_time_ms};

use crate::{RemoteClient, SourceSelection};
use super::{download_driver::core_error, maintenance::{MaintenanceRecovery, StateFile},
    platform::{decode_path, entity, open_private, NativeFiles}, record::ReceiverRecord,
    recovery::DestinationPurpose};

pub struct OwnedReceiverBeforeCommit {
    operation: String,
    stops: AtomicUsize,
    visits: AtomicUsize,
}

impl OwnedReceiverBeforeCommit {
    pub fn visits(&self) -> usize { self.visits.load(Ordering::Acquire) }

    pub(crate) fn before_commit(&self, operation: &str) -> Result<(), ClientError> {
        if operation != self.operation { return Ok(()); }
        self.visits.fetch_add(1, Ordering::AcqRel);
        if self.stops.fetch_update(Ordering::AcqRel, Ordering::Acquire, |stops|
            stops.checked_sub(1)).is_ok() {
            return Err("owned_fixture.receiver_before_commit".into());
        }
        Ok(())
    }
}

/// An exact-op simulated scarcity ceiling, applied only AFTER the real native
/// query. This never forges authentication, volume identity or free-space IO.
pub struct OwnedReceiverCapacityCeiling {
    operation: String,
    maximum: AtomicU64,
    observations: AtomicUsize,
}

impl OwnedReceiverCapacityCeiling {
    pub fn observations(&self) -> usize { self.observations.load(Ordering::Acquire) }
    pub fn release(&self) { self.maximum.store(u64::MAX, Ordering::Release); }

    pub(crate) fn clamp(&self, operation: &str, actual: u64) -> u64 {
        if operation != self.operation { return actual; }
        self.observations.fetch_add(1, Ordering::AcqRel);
        actual.min(self.maximum.load(Ordering::Acquire))
    }
}

#[derive(Debug)]
pub struct OwnedReceiverRecoverySnapshot {
    pub record_id: String,
    pub identity: UnifiedTransferIdentity,
    pub bound: bool,
    pub verified_offsets: Vec<u64>,
    pub verified_bytes: u64,
    pub commit_intent: bool,
    pub acceptance: bool,
    pub dispatched: bool,
    pub receipt: bool,
    pub confirmed: bool,
    pub retired: bool,
    pub paused: bool,
    pub disconnected_since: Option<u64>,
    pub auto_resume_failed_session_sha256: Option<String>,
}

#[derive(Debug)]
pub struct OwnedReceiverMaintenanceStep {
    pub next_skip: Option<usize>,
    pub selected_operation: Option<String>,
    pub outcome_code: Option<String>,
    pub resources_draining: bool,
}

pub struct OwnedReceiverRecovery { client: RemoteClient, root: PathBuf }

impl OwnedReceiverRecovery {
    pub fn new(client: RemoteClient, owned_root: &Path) -> Result<Self, ClientError> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize()
            .map_err(|_| "owned_fixture.workspace_unavailable")?;
        let approved = workspace.join(".validation/component-consumer-20261009").canonicalize()
            .map_err(|_| "owned_fixture.root_unavailable")?;
        let root = owned_root.canonicalize().map_err(|_| "owned_fixture.root_unavailable")?;
        if root.parent() != Some(approved.as_path()) || !root.is_dir()
            || !root.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("actual-"))
            || !client.core.root.starts_with(&root) {
            return Err("owned_fixture.root_outside_approval".into());
        }
        Ok(Self { client, root })
    }

    pub fn arm_before_commit(&self, operation: &str, stops: usize) -> Arc<OwnedReceiverBeforeCommit> {
        let gate = Arc::new(OwnedReceiverBeforeCommit { operation: operation.into(),
            stops: AtomicUsize::new(stops), visits: AtomicUsize::new(0) });
        self.client.core.native_file_owner.set_receiver_before_commit(gate.clone());
        gate
    }

    pub fn arm_capacity_ceiling(&self, operation: &str, maximum: u64) -> Arc<OwnedReceiverCapacityCeiling> {
        let gate = Arc::new(OwnedReceiverCapacityCeiling { operation: operation.into(),
            maximum: AtomicU64::new(maximum), observations: AtomicUsize::new(0) });
        self.client.core.native_file_owner.set_receiver_capacity_ceiling(gate.clone());
        gate
    }

    /// Bounded fixture-only metadata read under the very same native operation
    /// lease. The production driver must have returned before this succeeds.
    pub fn snapshot(&self, selection: &SourceSelection, operation: &str)
        -> Result<OwnedReceiverRecoverySnapshot, ClientError> {
        let scope = self.client.selected_scope(selection)?;
        let actor = {
            let inner = self.client.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            RemoteClient::check_locked(&inner, &scope)?;
            let source = inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
            TransferActor::ServerMember { member_id: source.record.member_card.as_ref()
                .ok_or("remote.request_context_changed")?.claims.member_id.clone(),
                device_id: scope.material.device.license().device_id().as_str().into() }
        };
        let native = self.client.core.native_file_owner.ready_receiver_files().ok_or("transfer.storage_unavailable")?;
        let owner = scope.material.identity.identity().person_id().as_str();
        let device = scope.material.device.license().device_id().as_str();
        let mut skip = 0;
        // This isolated fixture creates only a few records. A page budget is
        // explicit; no unbounded scan or body read is an observation method.
        for _ in 0..8 {
            let (records, next) = native.record_page(skip, 8).map_err(|_| "transfer.storage_unavailable")?;
            for (_, id) in records {
                let _lease = native.admit_operation(&id).map_err(|_| "transfer.conflict")?;
                let record = ReceiverRecord::recover_for_native_owner(native.reopen_record(&id)
                    .map_err(|_| "transfer.storage_unavailable")?, &id, owner, device)
                    .map_err(|_| "transfer.effect_uncertain")?;
                let facts = record.facts();
                let prepared = facts.preparation.as_ref().ok_or("transfer.invalid_state")?;
                if prepared.operation_id != operation { continue; }
                if prepared.source_id != scope.workspace_id || prepared.actor != actor {
                    return Err("remote.request_context_changed".into());
                }
                let identity = facts.descriptor.as_ref().map(|descriptor| descriptor.identity.clone())
                    .map(Ok).unwrap_or_else(|| canonical_transfer_identity(&prepared.source_id,
                        &prepared.actor, &prepared.operation_id)).map_err(|_| "transfer.invalid_request")?;
                let state = match StateFile::load_or_pause(native.reopen_state(&id)
                    .map_err(|_| "transfer.storage_unavailable")?, &id).map_err(|_| "transfer.effect_uncertain")? {
                    MaintenanceRecovery::Known(state) => state,
                    MaintenanceRecovery::ExplicitResumeRequired => return Err("transfer.effect_uncertain".into()),
                };
                let verified_bytes = facts.chunks.values().try_fold(0_u64, |bytes, chunk|
                    bytes.checked_add(u64::from(chunk.length))).ok_or("transfer.integrity")?;
                // Decoding only qualifies the original fixture locator; it
                // does not open or inspect any real public file.
                if !decode_path(&prepared.selection.parent_path_native)
                    .map_err(|_| "transfer.effect_uncertain")?.starts_with(&self.root) {
                    return Err("owned_fixture.file_outside_root".into());
                }
                return Ok(OwnedReceiverRecoverySnapshot { record_id: prepared.record_id.clone(), identity,
                    bound: facts.descriptor.is_some(), verified_offsets: facts.chunks.keys().copied().collect(),
                    verified_bytes, commit_intent: facts.commit_sha256.is_some(), acceptance: facts.acceptance.is_some(),
                    dispatched: facts.dispatched, receipt: facts.receipt.is_some(), confirmed: facts.confirmed,
                    retired: facts.retired, paused: state.state().paused,
                    disconnected_since: state.state().disconnected_since,
                    auto_resume_failed_session_sha256: state.state().auto_resume_failed_session_sha256.clone() });
            }
            match next { Some(next) if next > skip => skip = next, None => break,
                _ => return Err("transfer.conflict".into()) }
        }
        Err("transfer.not_found".into())
    }

    /// One real byte fault, only in an exact unfinished private stage beneath
    /// the approved fixture root. No receipt, journal or public file is changed.
    pub fn corrupt_verified_byte_for_fixture(&self, selection: &SourceSelection, operation: &str)
        -> Result<(), ClientError> {
        let original = self.snapshot(selection, operation)?;
        let scope = self.client.selected_scope(selection)?;
        let native = self.client.core.native_file_owner.ready_receiver_files().ok_or("transfer.storage_unavailable")?;
        let _lease = native.admit_operation(&original.record_id).map_err(|_| "transfer.conflict")?;
        let record = ReceiverRecord::recover_for_native_owner(native.reopen_record(&original.record_id)
            .map_err(|_| "transfer.storage_unavailable")?, &original.record_id,
            scope.material.identity.identity().person_id().as_str(),
            scope.material.device.license().device_id().as_str()).map_err(|_| "transfer.effect_uncertain")?;
        let facts = record.facts();
        let prepared = facts.preparation.as_ref().ok_or("transfer.invalid_state")?;
        let descriptor = facts.descriptor.as_ref().ok_or("transfer.invalid_state")?;
        let chunk = facts.chunks.values().next().ok_or("transfer.invalid_state")?;
        if !facts.retirement_allowed() || facts.confirmed || chunk.length == 0
            || !matches!(prepared.purpose, DestinationPurpose::UserSelected)
            || prepared.operation_id != operation || prepared.source_id != scope.workspace_id
            || descriptor.identity != original.identity
            || prepared.selection.private_directory_name != format!("yichen-receive-{}", prepared.receiver.preparation_id)
            || prepared.selection.staging_name != "content.bin" {
            return Err("transfer.invalid_state".into());
        }
        {
            let inner = self.client.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            RemoteClient::check_locked(&inner, &scope)?;
            let source = inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
            let member = source.record.member_card.as_ref().ok_or("remote.request_context_changed")?;
            let actor = TransferActor::ServerMember { member_id: member.claims.member_id.clone(),
                device_id: scope.material.device.license().device_id().as_str().into() };
            if prepared.actor != actor {
                return Err("remote.request_context_changed".into());
            }
        }
        let path = decode_path(&prepared.selection.parent_path_native).map_err(|_| "transfer.effect_uncertain")?;
        if !path.starts_with(&self.root) { return Err("owned_fixture.file_outside_root".into()); }
        let parent = native.open_selected_directory(&path).map_err(|_| "transfer.storage_unavailable")?;
        if entity(parent.snapshot().map_err(|_| "transfer.storage_unavailable")?)
            .map_err(|_| "transfer.effect_uncertain")? != prepared.selection.parent {
            return Err("transfer.conflict".into());
        }
        let private = open_private(&parent, std::ffi::OsStr::new(&prepared.selection.private_directory_name),
            &prepared.selection.private_directory, true).map_err(|_| "transfer.conflict")?;
        let mut stage = private.open_staging(std::ffi::OsStr::new(&prepared.selection.staging_name))
            .map_err(|_| "transfer.storage_unavailable")?;
        let before = stage.snapshot().map_err(|_| "transfer.storage_unavailable")?;
        if before.directory || before.length != descriptor.total_bytes
            || entity(before).map_err(|_| "transfer.effect_uncertain")? != prepared.selection.staging {
            return Err("transfer.conflict".into());
        }
        let bytes = stage.read_range(before, chunk.offset, 1).map_err(|_| "transfer.storage_unavailable")?;
        let byte = bytes.first().copied().ok_or("transfer.integrity")? ^ 0xff;
        stage.write_range(chunk.offset, &[byte]).map_err(|_| "transfer.storage_unavailable")?;
        stage.sync().map_err(|_| "transfer.storage_unavailable")?;
        let after = stage.snapshot().map_err(|_| "transfer.storage_unavailable")?;
        if after.length != before.length || entity(after).map_err(|_| "transfer.effect_uncertain")? != prepared.selection.staging {
            return Err("transfer.conflict".into());
        }
        Ok(())
    }

    /// Additional bounded acceptance turns use the unchanged production page,
    /// current success evidence, original admission/bulk and original driver.
    /// This does not accelerate the production timer or forge a reconnect.
    pub fn maintain_once(&self, skip: usize) -> Result<OwnedReceiverMaintenanceStep, ClientError> {
        let native: Arc<NativeFiles> = self.client.core.native_file_owner.ready_receiver_files()
            .ok_or("transfer.storage_unavailable")?;
        let owner = self.client.receiver_maintenance_owner().ok_or("remote.request_context_changed")?;
        let work = self.client.try_admit()?;
        let mut report = self.client.maintain_original_receivers(&native, &owner, skip, unix_time_ms()?,
            &self.client.core.native_file_owner.receiver_reconnects()).map_err(core_error)?;
        drop(work);
        let selected_operation = report.resume.as_ref().map(|candidate| candidate.operation_id().into());
        let result = if let Some(candidate) = report.resume.take() {
            let work = self.client.try_admit()?;
            let bulk = self.client.core.native_file_owner.begin_bulk()?;
            Some(self.client.resume_original_receiver(&native, candidate, work, bulk)?)
        } else { None };
        Ok(OwnedReceiverMaintenanceStep { next_skip: report.next_skip, selected_operation,
            outcome_code: result.as_ref().and_then(|result| result.outcome.as_ref().err()).map(|error| error.code().into()),
            resources_draining: result.is_some_and(|result| result.resources_draining) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_operation_before_commit_stop_is_finite_and_does_not_intercept_other_tasks() {
        let gate = OwnedReceiverBeforeCommit { operation: "original".into(), stops: AtomicUsize::new(1), visits: AtomicUsize::new(0) };
        gate.before_commit("another").unwrap();
        assert_eq!(gate.visits(), 0);
        assert_eq!(gate.before_commit("original").unwrap_err().code(), "owned_fixture.receiver_before_commit");
        assert_eq!(gate.visits(), 1);
        gate.before_commit("original").unwrap();
        assert_eq!(gate.visits(), 2);
    }

    #[test]
    fn exact_capacity_ceiling_counts_only_a_real_query_result_for_the_chosen_original_operation() {
        let gate = OwnedReceiverCapacityCeiling { operation: "original".into(), maximum: AtomicU64::new(5),
            observations: AtomicUsize::new(0) };
        assert_eq!(gate.clamp("other", 100), 100);
        assert_eq!(gate.observations(), 0);
        assert_eq!(gate.clamp("original", 100), 5);
        assert_eq!(gate.clamp("original", 3), 3);
        assert_eq!(gate.observations(), 2);
        gate.release();
        assert_eq!(gate.clamp("original", 100), 100);
    }
}
