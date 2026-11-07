//! Volatile ready-chunk admission over the single common fair scheduler. Task
//! state remains in the caller's original journal; a permit is never a completion receipt.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::core::CoreError;
use crate::scheduler::{
    FairTransferScheduler, QuantumLease, ScheduledTransfer, SchedulerLimits, TrafficClass,
};

struct ReadyState {
    fair: FairTransferScheduler,
    bindings: BTreeMap<String, ScheduledTransfer>,
    assigned: BTreeMap<String, QuantumLease>,
}

impl ReadyState {
    fn dispatch(&mut self) -> Result<(), CoreError> {
        for class in [
            TrafficClass::Control,
            TrafficClass::Realtime,
            TrafficClass::Bulk,
        ] {
            while let Some(lease) = self.fair.admit(class)? {
                let id = lease.task().transfer_id.clone();
                if self.assigned.insert(id, lease).is_some() {
                    return Err(CoreError::InvalidState);
                }
            }
        }
        Ok(())
    }

    fn abandon(&mut self, transfer_id: &str) -> Result<(), CoreError> {
        if let Some(lease) = self.assigned.remove(transfer_id) {
            self.fair.release(lease, false)?;
        } else {
            self.fair.withdraw_pending(transfer_id)?;
        }
        self.bindings.remove(transfer_id);
        self.dispatch()
    }
}

struct SharedState {
    ready: Mutex<ReadyState>,
    wake: Condvar,
}

#[derive(Clone)]
pub struct SharedTransferScheduler {
    state: Arc<SharedState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSchedulerSnapshot {
    pub ready_and_active_quanta: usize,
    pub bulk_reserved_bytes: u64,
    pub control_reserved_bytes: u64,
    pub realtime_reserved_bytes: u64,
}

impl SharedTransferScheduler {
    pub fn new(limits: SchedulerLimits) -> Result<Self, CoreError> {
        Ok(Self {
            state: Arc::new(SharedState {
                ready: Mutex::new(ReadyState {
                    fair: FairTransferScheduler::new(limits)?,
                    bindings: BTreeMap::new(),
                    assigned: BTreeMap::new(),
                }),
                wake: Condvar::new(),
            }),
        })
    }

    /// Call only after resolving the task/source/principal from current trusted
    /// authority. Enqueue actual ready ranges, not idle sockets or whole jobs.
    /// A task admits one quantum at a time; duplicates get bounded backpressure.
    pub fn acquire(
        &self,
        task: ScheduledTransfer,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<TransferQuantumPermit, CoreError> {
        if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(CoreError::SourceUnavailable);
        }
        let id = task.transfer_id.clone();
        let mut ready = self
            .state
            .ready
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(existing) = ready.bindings.get(&id) {
            return Err(if existing == &task {
                CoreError::LimitExceeded
            } else {
                CoreError::Conflict
            });
        }
        ready.fair.enqueue(task.clone())?;
        ready.bindings.insert(id.clone(), task);
        loop {
            ready.dispatch()?;
            self.state.wake.notify_all();
            if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
                ready.abandon(&id)?;
                self.state.wake.notify_all();
                return Err(CoreError::SourceUnavailable);
            }
            if let Some(lease) = ready.assigned.remove(&id) {
                return Ok(TransferQuantumPermit {
                    scheduler: self.clone(),
                    lease: Some(lease),
                });
            }
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(20));
            ready = self
                .state
                .wake
                .wait_timeout(ready, wait)
                .map_err(|_| CoreError::StorageUnavailable)?
                .0;
        }
    }

    pub fn snapshot(&self) -> Result<HostSchedulerSnapshot, CoreError> {
        let ready = self
            .state
            .ready
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        Ok(HostSchedulerSnapshot {
            ready_and_active_quanta: ready.fair.pending_and_active(),
            bulk_reserved_bytes: ready.fair.in_flight_bytes(TrafficClass::Bulk),
            control_reserved_bytes: ready.fair.in_flight_bytes(TrafficClass::Control),
            realtime_reserved_bytes: ready.fair.in_flight_bytes(TrafficClass::Realtime),
        })
    }

    fn release(&self, lease: QuantumLease) -> Result<(), CoreError> {
        let mut ready = self
            .state
            .ready
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let id = lease.task().transfer_id.clone();
        ready.fair.release(lease, false)?;
        ready.bindings.remove(&id);
        ready.dispatch()?;
        self.state.wake.notify_all();
        Ok(())
    }
}

pub struct TransferQuantumPermit {
    scheduler: SharedTransferScheduler,
    lease: Option<QuantumLease>,
}

impl TransferQuantumPermit {
    pub fn release(mut self) -> Result<(), CoreError> {
        self.scheduler
            .release(self.lease.take().ok_or(CoreError::InvalidState)?)
    }
}

impl Drop for TransferQuantumPermit {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            let _ = self.scheduler.release(lease);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    fn task(id: &str, source: &str, principal: &str, class: TrafficClass) -> ScheduledTransfer {
        ScheduledTransfer {
            transfer_id: id.into(),
            source_id: source.into(),
            principal_id: principal.into(),
            class,
            quantum_bytes: 8,
        }
    }
    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }
    fn scheduler() -> SharedTransferScheduler {
        SharedTransferScheduler::new(SchedulerLimits {
            max_bulk_parallel: 1,
            ..SchedulerLimits::default()
        })
        .unwrap()
    }

    #[test]
    fn common_ready_quantum_admission_yields_across_domains_and_reserves_control() {
        let scheduler = scheduler();
        let first = scheduler
            .acquire(
                task("file", "source-a", "member", TrafficClass::Bulk),
                deadline(),
                &AtomicBool::new(false),
            )
            .unwrap();
        let worker_scheduler = scheduler.clone();
        let (done, received) = mpsc::channel();
        let worker = thread::spawn(move || {
            let permit = worker_scheduler
                .acquire(
                    task("appearance", "source-b", "member", TrafficClass::Bulk),
                    deadline(),
                    &AtomicBool::new(false),
                )
                .unwrap();
            done.send(()).unwrap();
            permit.release().unwrap();
        });
        let bound = deadline();
        while scheduler.snapshot().unwrap().ready_and_active_quanta < 2 {
            assert!(Instant::now() < bound);
            thread::sleep(Duration::from_millis(1));
        }
        let control = scheduler
            .acquire(
                task("control", "source-a", "member", TrafficClass::Control),
                deadline(),
                &AtomicBool::new(false),
            )
            .unwrap();
        let realtime = scheduler
            .acquire(
                task("realtime", "source-a", "member", TrafficClass::Realtime),
                deadline(),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert!(
            received.try_recv().is_err(),
            "bulk permit remains owned by the actual file range"
        );
        assert_eq!(scheduler.snapshot().unwrap().bulk_reserved_bytes, 8);
        drop(control);
        drop(realtime);
        first.release().unwrap();
        received.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.join().unwrap();
        assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
    }

    #[test]
    fn waiting_timeout_removes_phantom_ready_task_without_stealing_active_permit() {
        let scheduler = scheduler();
        let active = scheduler
            .acquire(
                task("active", "a", "one", TrafficClass::Bulk),
                deadline(),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert!(matches!(
            scheduler.acquire(
                task("expired", "b", "two", TrafficClass::Bulk),
                Instant::now() + Duration::from_millis(5),
                &AtomicBool::new(false)
            ),
            Err(CoreError::SourceUnavailable)
        ));
        assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 1);
        assert_eq!(scheduler.snapshot().unwrap().bulk_reserved_bytes, 8);
        drop(active);
        assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
    }

    #[test]
    fn duplicate_range_is_backpressure_and_changed_binding_is_conflict() {
        let scheduler = scheduler();
        let original = task("same", "a", "one", TrafficClass::Bulk);
        let active = scheduler
            .acquire(original.clone(), deadline(), &AtomicBool::new(false))
            .unwrap();
        assert!(matches!(
            scheduler.acquire(original.clone(), deadline(), &AtomicBool::new(false)),
            Err(CoreError::LimitExceeded)
        ));
        assert!(matches!(
            scheduler.acquire(
                task("same", "b", "two", TrafficClass::Bulk),
                deadline(),
                &AtomicBool::new(false)
            ),
            Err(CoreError::Conflict)
        ));
        drop(active);
        scheduler
            .acquire(original, deadline(), &AtomicBool::new(false))
            .unwrap()
            .release()
            .unwrap();
        assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
    }

    #[test]
    fn cancellation_before_admission_has_no_scheduler_task_or_business_effect() {
        let scheduler = scheduler();
        assert!(matches!(
            scheduler.acquire(
                task("cancelled", "a", "one", TrafficClass::Bulk),
                deadline(),
                &AtomicBool::new(true)
            ),
            Err(CoreError::SourceUnavailable)
        ));
        assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
    }
}
