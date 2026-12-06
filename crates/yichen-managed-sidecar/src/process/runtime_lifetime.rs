use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

type InvalidationObserver = dyn Fn() + Send + Sync + 'static;

struct ManagerLifetime {
    generation: AtomicU64,
}

struct WorkerLifetime {
    generation: u64,
    current: AtomicBool,
    ended: AtomicBool,
    observers: Mutex<Vec<Weak<InvalidationObserver>>>,
}

pub(super) struct RuntimeLifetime {
    manager: Arc<ManagerLifetime>,
    worker: Arc<WorkerLifetime>,
}

impl Default for RuntimeLifetime {
    fn default() -> Self {
        Self {
            manager: Arc::new(ManagerLifetime {
                generation: AtomicU64::new(0),
            }),
            worker: Arc::new(WorkerLifetime {
                generation: 0,
                current: AtomicBool::new(false),
                ended: AtomicBool::new(false),
                observers: Mutex::new(Vec::new()),
            }),
        }
    }
}

impl RuntimeLifetime {
    pub(super) fn advance(&mut self, generation: u64) {
        self.invalidate();
        self.worker = Arc::new(WorkerLifetime {
            generation,
            current: AtomicBool::new(true),
            ended: AtomicBool::new(false),
            observers: Mutex::new(Vec::new()),
        });
        self.manager.generation.store(generation, Ordering::Release);
    }

    pub(super) fn invalidate(&self) {
        self.worker.current.store(false, Ordering::Release);
        let observers = self
            .worker
            .observers
            .lock()
            .map(|mut observers| {
                let current: Vec<_> = observers.iter().filter_map(Weak::upgrade).collect();
                observers.clear();
                current
            })
            .unwrap_or_default();
        for observer in observers {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer()));
        }
    }

    pub(super) fn observe_ended(&self) {
        self.worker.ended.store(true, Ordering::Release);
        self.invalidate();
    }

    pub(super) fn witness(&self) -> ManagedSidecarRuntimeWitness {
        ManagedSidecarRuntimeWitness {
            manager: Arc::downgrade(&self.manager),
            worker: Arc::clone(&self.worker),
        }
    }
}

impl Drop for RuntimeLifetime {
    fn drop(&mut self) {
        self.invalidate();
    }
}

/// Native observation only. Neither a task grant nor a serializable credential.
#[derive(Clone)]
pub struct ManagedSidecarRuntimeWitness {
    manager: Weak<ManagerLifetime>,
    worker: Arc<WorkerLifetime>,
}

impl ManagedSidecarRuntimeWitness {
    #[must_use]
    pub fn worker_generation(&self) -> u64 {
        self.worker.generation
    }

    #[must_use]
    pub fn is_current(&self) -> bool {
        self.worker.generation != 0
            && self.worker.current.load(Ordering::Acquire)
            && self.manager.upgrade().is_some_and(|manager| {
                manager.generation.load(Ordering::Acquire) == self.worker.generation
            })
    }

    #[must_use]
    pub fn interruption_proof(&self) -> Option<ManagedSidecarInterruptedProof> {
        (self.worker.generation != 0 && !self.is_current()).then(|| {
            ManagedSidecarInterruptedProof {
                worker: Arc::clone(&self.worker),
            }
        })
    }

    #[must_use]
    pub fn ended_proof(&self) -> Option<ManagedSidecarEndedProof> {
        self.worker
            .ended
            .load(Ordering::Acquire)
            .then(|| ManagedSidecarEndedProof {
                worker: Arc::clone(&self.worker),
            })
    }

    /// Observer must be nonblocking and must not enter the manager. It only
    /// wakes existing consumers; it must not dispatch, recover or retry work.
    pub fn subscribe_invalidation(
        &self,
        observer: impl Fn() + Send + Sync + 'static,
    ) -> ManagedSidecarRuntimeSubscription {
        let observer: Arc<InvalidationObserver> = Arc::new(observer);
        let mut pending = false;
        if let Ok(mut observers) = self.worker.observers.lock() {
            observers.retain(|observer| observer.strong_count() != 0);
            if self.is_current() {
                observers.push(Arc::downgrade(&observer));
            } else {
                pending = true;
            }
        }
        if pending {
            observer();
        }
        ManagedSidecarRuntimeSubscription {
            _observer: observer,
        }
    }
}

/// Keeps one read-only native wakeup registered. No background worker exists.
pub struct ManagedSidecarRuntimeSubscription {
    _observer: Arc<InvalidationObserver>,
}

/// A native manager retired this exact control incarnation. This does not say
/// that the operating-system child has exited or that pending I/O had no effect.
#[derive(Clone)]
pub struct ManagedSidecarInterruptedProof {
    worker: Arc<WorkerLifetime>,
}

impl ManagedSidecarInterruptedProof {
    #[must_use]
    pub fn matches(&self, witness: &ManagedSidecarRuntimeWitness) -> bool {
        Arc::ptr_eq(&self.worker, &witness.worker)
    }
}

/// Issued only after native wait/reap or confirmed termination observed an exit.
#[derive(Clone)]
pub struct ManagedSidecarEndedProof {
    worker: Arc<WorkerLifetime>,
}

impl ManagedSidecarEndedProof {
    #[must_use]
    pub fn matches(&self, witness: &ManagedSidecarRuntimeWitness) -> bool {
        Arc::ptr_eq(&self.worker, &witness.worker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_witness_unstarted_unavailable_or_drop_never_proves_process_end() {
        let mut state = RuntimeLifetime::default();
        assert!(state.witness().interruption_proof().is_none());
        state.advance(1);
        let witness = state.witness();
        assert!(witness.is_current());
        drop(state);
        assert!(witness.interruption_proof().unwrap().matches(&witness));
        assert!(witness.ended_proof().is_none());
    }

    #[test]
    fn runtime_witness_generation_change_is_not_physical_end_and_cannot_cross_manager() {
        let mut first = RuntimeLifetime::default();
        first.advance(1);
        let old = first.witness();
        first.advance(2);
        assert!(!old.is_current());
        assert!(old.ended_proof().is_none());
        assert!(!old.interruption_proof().unwrap().matches(&first.witness()));
        let mut other = RuntimeLifetime::default();
        other.advance(1);
        assert!(!old.interruption_proof().unwrap().matches(&other.witness()));
    }

    #[test]
    fn runtime_witness_only_explicit_native_exit_observation_issues_ended_proof() {
        let mut state = RuntimeLifetime::default();
        state.advance(1);
        let old = state.witness();
        state.invalidate();
        assert!(old.interruption_proof().is_some());
        assert!(old.ended_proof().is_none());
        state.observe_ended();
        let ended = old.ended_proof().unwrap();
        assert!(ended.matches(&old));
        state.advance(2);
        assert!(!ended.matches(&state.witness()));
        assert!(old.ended_proof().is_some());
    }

    #[test]
    fn runtime_witness_notifications_are_one_shot_and_dropped_subscribers_do_not_run() {
        use std::sync::atomic::AtomicUsize;
        let mut state = RuntimeLifetime::default();
        state.advance(1);
        let witness = state.witness();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let _subscription = witness.subscribe_invalidation(move || {
            observed.fetch_add(1, Ordering::SeqCst);
        });
        let dropped = Arc::clone(&calls);
        drop(witness.subscribe_invalidation(move || {
            dropped.fetch_add(100, Ordering::SeqCst);
        }));
        state.invalidate();
        state.invalidate();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(witness.ended_proof().is_none());
        state.advance(2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let late = Arc::clone(&calls);
        let _late = witness.subscribe_invalidation(move || {
            late.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(state.witness().is_current());
    }
}
