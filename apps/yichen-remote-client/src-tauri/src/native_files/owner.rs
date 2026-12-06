use std::{path::Path, sync::{Arc, Condvar, Mutex}, time::{Duration, Instant}};

use yichen_file_native::NativeError;
use yichen_file_worker::{FileWorkerConfig, NativeWorkerLifecycle};

use super::{byte_channel::ByteChannel, windows::NativeFiles};
use super::receiver_capacity::{ReceiverBulkSlots, ReceiverBulkSlot, ReceiverCapacityError,
    ReceiverCapacityObservation, ReceiverVolumeKey};
use crate::state::NativeWork;

enum Phase {
    Empty,
    Starting { lifecycle: Option<NativeWorkerLifecycle> },
    Ready { files: Arc<NativeFiles>, lifecycle: NativeWorkerLifecycle, generation: String },
    Retiring { lifecycle: NativeWorkerLifecycle },
}

struct State { closed: bool, phase: Phase }

/// One native worker owner, not a transfer queue. Original task owners keep
/// their own file capabilities; closing a view never calls shutdown here.
pub(crate) struct NativeOwner {
    state: Mutex<State>,
    changed: Condvar,
    bulk: Arc<Mutex<ReceiverBulkSlots>>,
    binary_tails: Mutex<Vec<BinaryTail>>,
    binary_drain: Mutex<()>,
    scheduler: Mutex<Option<yichen_transfer::SharedTransferScheduler>>,
    receiver_reconnects: super::receiver_retirement::ReconnectFacts,
    #[cfg(feature = "owned-consumer-fixture")]
    receiver_before_commit: Mutex<Option<Arc<super::receiver_resume_fixture::OwnedReceiverBeforeCommit>>>,
    #[cfg(feature = "owned-consumer-fixture")]
    receiver_capacity_ceiling: Mutex<Option<Arc<super::receiver_resume_fixture::OwnedReceiverCapacityCeiling>>>,
}

/// This accounts only native execution ownership, not tasks or file quotas.
pub(crate) struct BulkPermit {
    slots: Arc<Mutex<ReceiverBulkSlots>>, slot: ReceiverBulkSlot,
    #[cfg(feature = "owned-consumer-fixture")]
    capacity_ceiling: Option<Arc<super::receiver_resume_fixture::OwnedReceiverCapacityCeiling>>,
}
impl Drop for BulkPermit {
    fn drop(&mut self) { self.slots.lock().unwrap_or_else(|error| error.into_inner()).release(&self.slot); }
}

impl BulkPermit {
    #[cfg(feature = "owned-consumer-fixture")]
    pub(super) fn clamp_observed_capacity_for_fixture(&self, operation: &str, actual: u64) -> u64 {
        self.capacity_ceiling.as_ref().map_or(actual, |gate| gate.clamp(operation, actual))
    }

    pub(crate) fn capacity_observation(&self) -> Result<ReceiverCapacityObservation, ReceiverCapacityError> {
        self.slots.lock().map_err(|_| ReceiverCapacityError::ObservationUnavailable)?.observation(&self.slot)
    }

    pub(crate) fn reserve_capacity(&self, observation: ReceiverCapacityObservation, volume: ReceiverVolumeKey,
        available: u64, remaining: u64) -> Result<(), ReceiverCapacityError> {
        self.slots.lock().map_err(|_| ReceiverCapacityError::ObservationUnavailable)?
            .reserve_observed(&self.slot, observation, volume, Ok(available), remaining)
    }

    pub(crate) fn received_verified(&self, length: u32) -> Result<(), ReceiverCapacityError> {
        self.slots.lock().map_err(|_| ReceiverCapacityError::ObservationUnavailable)?.verified(&self.slot, length)
    }
}

struct BinaryTail { channel: ByteChannel, _work: NativeWork, _bulk: BulkPermit,
    _original_upload: Option<super::workspace_port::source_checkpoint::UploadExecutionLease> }

impl Default for NativeOwner {
    fn default() -> Self {
        Self { state: Mutex::new(State { closed: false, phase: Phase::Empty }), changed: Condvar::new(),
            bulk: Arc::default(), binary_tails: Mutex::new(Vec::new()), binary_drain: Mutex::new(()),
            scheduler: Mutex::new(None), receiver_reconnects: Default::default(),
            #[cfg(feature = "owned-consumer-fixture")]
            receiver_before_commit: Mutex::new(None),
            #[cfg(feature = "owned-consumer-fixture")]
            receiver_capacity_ceiling: Mutex::new(None) }
    }
}

impl NativeOwner {
    pub(crate) fn receiver_reconnects(&self) -> super::receiver_retirement::ReconnectFacts {
        self.receiver_reconnects.clone()
    }

    #[cfg(feature = "owned-consumer-fixture")]
    pub(crate) fn set_receiver_before_commit(&self, gate: Arc<super::receiver_resume_fixture::OwnedReceiverBeforeCommit>) {
        *self.receiver_before_commit.lock().unwrap_or_else(|error| error.into_inner()) = Some(gate);
    }

    #[cfg(feature = "owned-consumer-fixture")]
    pub(crate) fn set_receiver_capacity_ceiling(&self, gate: Arc<super::receiver_resume_fixture::OwnedReceiverCapacityCeiling>) {
        *self.receiver_capacity_ceiling.lock().unwrap_or_else(|error| error.into_inner()) = Some(gate);
    }

    #[cfg(feature = "owned-consumer-fixture")]
    pub(crate) fn receiver_before_commit(&self, operation: &str) -> Result<(), yichen_interconnect::client::ClientError> {
        let gate = self.receiver_before_commit.lock().unwrap_or_else(|error| error.into_inner()).clone();
        if let Some(gate) = gate { gate.before_commit(operation)?; }
        Ok(())
    }

    /// A sparse maintenance turn can use only the already live owner. It does
    /// not wait for startup, replace a worker, or consume the bulk budget.
    pub(crate) fn ready_receiver_files(&self) -> Option<Arc<NativeFiles>> {
        let state = self.state.try_lock().ok()?;
        if state.closed { return None; }
        match &state.phase {
            Phase::Ready { files, lifecycle, generation }
                if lifecycle.snapshot().generation.as_ref() == Some(generation) && !lifecycle.actual_exit() => Some(files.clone()),
            _ => None,
        }
    }

    pub(crate) fn begin_bulk(&self) -> Result<BulkPermit, &'static str> {
        let state = self.state.lock().map_err(|_| "client.state_unavailable")?;
        if state.closed { return Err("client.stopped"); }
        let limit = yichen_transfer::scheduler::SchedulerLimits::default().max_bulk_parallel as usize;
        let slot = self.bulk.lock().map_err(|_| "client.state_unavailable")?.admit(limit)?;
        Ok(BulkPermit { slots: self.bulk.clone(), slot,
            #[cfg(feature = "owned-consumer-fixture")]
            capacity_ceiling: self.receiver_capacity_ceiling.lock().unwrap_or_else(|error| error.into_inner()).clone() })
    }

    pub(crate) fn stop_bulk_admission(&self) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).closed = true;
    }

    pub(crate) fn scheduler(&self) -> Result<yichen_transfer::SharedTransferScheduler, yichen_transfer::core::CoreError> {
        let mut scheduler = self.scheduler.lock().map_err(|_| yichen_transfer::core::CoreError::StorageUnavailable)?;
        if scheduler.is_none() { *scheduler = Some(yichen_transfer::SharedTransferScheduler::new(Default::default())?); }
        Ok(scheduler.as_ref().expect("initialized scheduler").clone())
    }

    pub(crate) fn retain_binary_tail(&self, channel: ByteChannel, work: NativeWork, bulk: BulkPermit) {
        self.retain_upload_binary_tail(channel, work, bulk, None);
    }

    pub(crate) fn retain_upload_binary_tail(&self, channel: ByteChannel, work: NativeWork, bulk: BulkPermit,
        original: Option<super::workspace_port::source_checkpoint::UploadExecutionLease>) {
        // Only a driver admitted by this native owner can reach this method.
        // No RemoteClient/Scope/guard is retained, so there is no Core cycle.
        self.binary_tails.lock().unwrap_or_else(|error| error.into_inner())
            .push(BinaryTail { channel, _work: work, _bulk: bulk, _original_upload: original });
    }

    pub(crate) fn drain_binary_until(&self, deadline: Instant) -> bool {
        let Ok(_drain) = self.binary_drain.try_lock() else { return false; };
        let tails = std::mem::take(&mut *self.binary_tails.lock().unwrap_or_else(|error| error.into_inner()));
        let mut pending = Vec::new();
        for mut tail in tails {
            if !tail.channel.close_until(deadline) { pending.push(tail); }
            // Only successful actual joins drop the original two permits.
        }
        let mut tails = self.binary_tails.lock().unwrap_or_else(|error| error.into_inner());
        tails.extend(pending);
        tails.is_empty()
    }

    /// Called inside the client's existing bounded native-work admission.
    /// The caller supplies only the fixed native app root and worker asset.
    pub(crate) fn acquire(&self, root: &Path, config: FileWorkerConfig) -> Result<Arc<NativeFiles>, NativeError> {
        {
            let mut state = self.state.lock().map_err(|_| NativeError::Unavailable)?;
            if state.closed { return Err(NativeError::Unavailable); }
            match &state.phase {
                Phase::Ready { files, lifecycle, generation } => {
                    let snapshot = lifecycle.snapshot();
                    if snapshot.generation.as_ref() == Some(generation) && !lifecycle.actual_exit() {
                        return Ok(files.clone());
                    }
                    let lifecycle = lifecycle.clone();
                    lifecycle.request_stop();
                    state.phase = Phase::Retiring { lifecycle };
                    return Err(NativeError::Unavailable);
                }
                Phase::Retiring { lifecycle } if fully_stopped(lifecycle) => state.phase = Phase::Empty,
                Phase::Empty => {},
                _ => return Err(NativeError::Unavailable),
            }
            state.phase = Phase::Starting { lifecycle: None };
        }

        // Startup and filesystem IO never hold the service mutex. The observer
        // publishes ownership before launch can fail or race app shutdown.
        let launched = NativeFiles::launch(root, config, |lifecycle| {
            let mut state = self.state.lock().map_err(|_| NativeError::Unavailable)?;
            if state.closed { lifecycle.request_stop(); }
            state.phase = Phase::Starting { lifecycle: Some(lifecycle) };
            self.changed.notify_all();
            Ok(())
        });
        let mut state = self.state.lock().map_err(|_| NativeError::Unavailable)?;
        let lifecycle = match &state.phase {
            Phase::Starting { lifecycle } => lifecycle.clone(),
            _ => None,
        };
        match launched {
            Ok(files) if !state.closed => {
                let lifecycle = files.lifecycle();
                let Some(generation) = lifecycle.snapshot().generation else {
                    lifecycle.request_stop();
                    state.phase = Phase::Retiring { lifecycle };
                    self.changed.notify_all();
                    return Err(NativeError::Unavailable);
                };
                let files = Arc::new(files);
                state.phase = Phase::Ready { files: files.clone(), lifecycle, generation };
                self.changed.notify_all();
                Ok(files)
            }
            result => {
                state.phase = match lifecycle {
                    Some(lifecycle) => { lifecycle.request_stop(); Phase::Retiring { lifecycle } },
                    None => Phase::Empty,
                };
                self.changed.notify_all();
                Err(result.err().unwrap_or(NativeError::Unavailable))
            }
        }
    }

    /// An IO failure can retire only the exact worker used by that caller.
    /// Its slot remains held until the original lifecycle is actually finished.
    pub(super) fn retire_failed(&self, files: &Arc<NativeFiles>) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Phase::Ready { files: current, lifecycle, .. } = &state.phase
            && Arc::ptr_eq(current, files) {
            let lifecycle = lifecycle.clone();
            lifecycle.request_stop();
            state.phase = Phase::Retiring { lifecycle };
            self.changed.notify_all();
        }
    }

    pub(crate) fn shutdown_until(&self, deadline: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        if let Phase::Ready { lifecycle, .. } = &state.phase {
            let lifecycle = lifecycle.clone();
            lifecycle.request_stop();
            state.phase = Phase::Retiring { lifecycle };
        }
        loop {
            let lifecycle = match &state.phase {
                Phase::Empty => return true,
                Phase::Starting { lifecycle: None } => None,
                Phase::Starting { lifecycle: Some(lifecycle) }
                | Phase::Ready { lifecycle, .. } | Phase::Retiring { lifecycle } => Some(lifecycle.clone()),
            };
            if let Some(lifecycle) = lifecycle {
                lifecycle.request_stop();
                drop(state);
                if !lifecycle.wait_stopped_until(deadline) { return false; }
                while !fully_stopped(&lifecycle) {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { return false; };
                    std::thread::sleep(remaining.min(Duration::from_millis(10)));
                }
                state = self.state.lock().unwrap_or_else(|error| error.into_inner());
                // Startup must also finish publishing/failing before shutdown
                // is complete; a child exit alone cannot release its work slot.
                if !matches!(state.phase, Phase::Starting { .. }) {
                    state.phase = Phase::Empty;
                    return true;
                }
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { return false; };
            state = self.changed.wait_timeout(state, remaining)
                .unwrap_or_else(|error| error.into_inner()).0;
        }
    }
}

impl Drop for NativeOwner {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|error| error.into_inner());
        match &state.phase {
            Phase::Starting { lifecycle: Some(lifecycle) }
            | Phase::Ready { lifecycle, .. } | Phase::Retiring { lifecycle } => lifecycle.request_stop(),
            _ => {},
        }
    }
}

fn fully_stopped(lifecycle: &NativeWorkerLifecycle) -> bool {
    let snapshot = lifecycle.snapshot();
    lifecycle.actual_exit() && snapshot.host_io_threads == 0 && snapshot.host_supervisor_threads == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_native_owner_keeps_original_limit_and_shutdown_never_fabricates_release() {
        let owner = NativeOwner::default();
        let first = owner.begin_bulk().unwrap();
        let second = owner.begin_bulk().unwrap();
        assert!(matches!(owner.begin_bulk(), Err("remote.control_busy")));
        assert_eq!(owner.bulk.lock().unwrap().active_slots(), 2);
        owner.stop_bulk_admission();
        assert!(owner.drain_binary_until(Instant::now()));
        assert_eq!(owner.bulk.lock().unwrap().active_slots(), 2);
        assert!(matches!(owner.begin_bulk(), Err("client.stopped")));
        drop(first);
        assert_eq!(owner.bulk.lock().unwrap().active_slots(), 1);
        drop(second);
        assert_eq!(owner.bulk.lock().unwrap().active_slots(), 0);
        assert!(matches!(owner.begin_bulk(), Err("client.stopped")));
    }

    #[test]
    fn original_bulk_permit_drop_releases_its_receive_bytes_but_shutdown_does_not() {
        let owner = NativeOwner::default();
        let volume = ReceiverVolumeKey::WindowsLocal { volume_namespace_utf16: "i:".encode_utf16().collect(), serial: 7 };
        let first = owner.begin_bulk().unwrap();
        first.reserve_capacity(first.capacity_observation().unwrap(), volume.clone(), 100, 70).unwrap();
        let second = owner.begin_bulk().unwrap();
        assert_eq!(second.reserve_capacity(second.capacity_observation().unwrap(), volume.clone(), 100, 31),
            Err(ReceiverCapacityError::InsufficientSpace));
        owner.stop_bulk_admission();
        assert!(owner.drain_binary_until(Instant::now()));
        assert_eq!(owner.bulk.lock().unwrap().reserved(&first.slot), Some(70));
        drop(first);
        second.reserve_capacity(second.capacity_observation().unwrap(), volume, 100, 100).unwrap();
        second.received_verified(40).unwrap();
        assert_eq!(owner.bulk.lock().unwrap().reserved(&second.slot), Some(60));
        drop(second);
        assert_eq!(owner.bulk.lock().unwrap().active_slots(), 0);
    }

    #[test]
    fn unused_native_owner_shutdown_is_terminal_without_starting_a_worker() {
        let owner = NativeOwner::default();
        assert!(owner.shutdown_until(Instant::now()));
        let root = Path::new("invalid-never-opened-root");
        assert!(matches!(owner.acquire(root, FileWorkerConfig::production(root.to_owned())), Err(NativeError::Unavailable)));
    }

    #[test]
    fn starting_native_owner_timeout_keeps_admission_closed_until_startup_returns() {
        let owner = NativeOwner::default();
        owner.state.lock().unwrap().phase = Phase::Starting { lifecycle: None };
        assert!(!owner.shutdown_until(Instant::now()));
        let state = owner.state.lock().unwrap();
        assert!(state.closed);
        assert!(matches!(state.phase, Phase::Starting { lifecycle: None }));
        drop(state);
        owner.state.lock().unwrap().phase = Phase::Empty;
        assert!(owner.shutdown_until(Instant::now()));
    }
}
