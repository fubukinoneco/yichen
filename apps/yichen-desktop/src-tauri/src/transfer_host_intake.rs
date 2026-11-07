//! Handle lookup and bounded intake reservations; no native or journal work is
//! performed while holding the registry lock.
use super::{CoreError, HostedTaskHandle, TASK_LIMIT};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
pub(super) struct HostTaskRegistry {
    inner: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    tasks: BTreeMap<String, Arc<HostedTaskHandle>>,
    admissions: BTreeMap<String, Arc<Admission>>,
}

struct Admission {
    transfer_id: String,
    request_sha256: String,
    serial: Mutex<()>,
}

pub(super) struct IntakeReservation {
    registry: Arc<HostTaskRegistry>,
    key: String,
    admission: Arc<Admission>,
}

impl HostTaskRegistry {
    pub(super) fn get(&self, key: &str) -> Result<Arc<HostedTaskHandle>, CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .tasks.get(key).cloned().ok_or(CoreError::SourceUnavailable)
    }

    pub(super) fn reserve(self: &Arc<Self>, key: &str, transfer_id: &str, request_sha256: &str)
        -> Result<IntakeReservation, CoreError> {
        let mut inner = self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let admission = if let Some(admission) = inner.admissions.get(key) {
            if admission.transfer_id != transfer_id || admission.request_sha256 != request_sha256 {
                return Err(CoreError::Conflict);
            }
            Arc::clone(admission)
        } else {
            if inner.admissions.len() >= TASK_LIMIT { return Err(CoreError::LimitExceeded); }
            if !inner.tasks.contains_key(transfer_id) && occupied(&inner) >= TASK_LIMIT {
                return Err(CoreError::LimitExceeded);
            }
            let admission = Arc::new(Admission { transfer_id: transfer_id.to_owned(),
                request_sha256: request_sha256.to_owned(), serial: Mutex::new(()) });
            inner.admissions.insert(key.to_owned(), Arc::clone(&admission));
            admission
        };
        Ok(IntakeReservation { registry: Arc::clone(self), key: key.to_owned(), admission })
    }

    pub(super) fn insert(&self, key: String, handle: Arc<HostedTaskHandle>) -> Result<(), CoreError> {
        let mut inner = self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(current) = inner.tasks.get(&key) {
            return if Arc::ptr_eq(current, &handle) { Ok(()) } else { Err(CoreError::Conflict) };
        }
        if !inner.admissions.values().any(|admission| admission.transfer_id == key)
            && occupied(&inner) >= TASK_LIMIT {
            return Err(CoreError::LimitExceeded);
        }
        inner.tasks.insert(key, handle);
        Ok(())
    }

    pub(super) fn snapshot(&self) -> Result<Vec<(String, Arc<HostedTaskHandle>)>, CoreError> {
        Ok(self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .tasks.iter().map(|(key, handle)| (key.clone(), Arc::clone(handle))).collect())
    }

    pub(super) fn try_snapshot(&self) -> Result<Option<Vec<(String, Arc<HostedTaskHandle>)>>, CoreError> {
        let inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        Ok(Some(inner.tasks.iter().map(|(key, handle)| (key.clone(), Arc::clone(handle))).collect()))
    }

    /// The caller already checked the immutable terminal journal fact outside
    /// this lock. A concurrent replacement or a live effect must be retained.
    pub(super) fn remove_if_idle(&self, key: &str, candidate: &Arc<HostedTaskHandle>) -> Result<(), CoreError> {
        let retired = {
            let mut inner = self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?;
            if inner.admissions.values().any(|admission| admission.transfer_id == key)
                || !inner.tasks.get(key).is_some_and(|current| Arc::ptr_eq(current, candidate)) {
                return Ok(());
            }
            let Some(_idle) = candidate.ranges.try_idle()? else { return Ok(()); };
            let hosted = match candidate.try_lock() {
                Ok(hosted) => hosted,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
                Err(_) => return Err(CoreError::StorageUnavailable),
            };
            if hosted.finish_running { return Ok(()); }
            inner.tasks.remove(key)
        };
        // Native Drop may have a real close tail; it is never under map lock.
        drop(retired);
        Ok(())
    }
}

fn occupied(inner: &Registry) -> usize {
    inner.tasks.len() + inner.admissions.values()
        .filter(|admission| !inner.tasks.contains_key(&admission.transfer_id)).count()
}

impl IntakeReservation {
    pub(super) fn lock(&self) -> Result<MutexGuard<'_, ()>, CoreError> {
        self.admission.serial.lock().map_err(|_| CoreError::StorageUnavailable)
    }

    pub(super) fn try_lock(&self) -> Result<Option<MutexGuard<'_, ()>>, CoreError> {
        match self.admission.serial.try_lock() {
            Ok(guard) => Ok(Some(guard)),
            Err(std::sync::TryLockError::WouldBlock) => Ok(None),
            Err(_) => Err(CoreError::StorageUnavailable),
        }
    }
}

impl Drop for IntakeReservation {
    fn drop(&mut self) {
        let mut inner = self.registry.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.admissions.get(&self.key).is_some_and(|current| Arc::ptr_eq(current, &self.admission))
            && Arc::strong_count(&self.admission) == 2 {
            inner.admissions.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn ram_readiness_snapshot_skips_contention_then_recovers() {
        let registry = HostTaskRegistry::default();
        let guard = registry.inner.lock().unwrap();
        assert!(registry.try_snapshot().unwrap().is_none());
        drop(guard);
        assert!(registry.try_snapshot().unwrap().unwrap().is_empty());
    }

    #[test]
    fn slow_original_operation_does_not_hold_other_intake_or_handle_lookup() {
        let registry = Arc::new(HostTaskRegistry::default());
        let slow = registry.reserve("source-operation", "slow", "original-payload").unwrap();
        let slow_guard = slow.lock().unwrap();
        let repeated = registry.reserve("source-operation", "slow", "original-payload").unwrap();
        assert!(Arc::ptr_eq(&slow.admission, &repeated.admission));
        assert!(matches!(repeated.admission.serial.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        assert!(repeated.try_lock().unwrap().is_none(), "a Query cannot wait for the original intake owner");
        assert!(matches!(registry.reserve("source-operation", "slow", "different-payload"), Err(CoreError::Conflict)));
        assert!(matches!(registry.reserve("source-operation", "another-actor-id", "original-payload"), Err(CoreError::Conflict)));
        let (completed, result) = mpsc::channel();
        let independent = Arc::clone(&registry);
        let worker = std::thread::spawn(move || {
            let normal = independent.reserve("other-operation", "normal", "normal-payload").unwrap();
            let _serial = normal.lock().unwrap();
            assert!(matches!(independent.get("absent"), Err(CoreError::SourceUnavailable)));
            completed.send(()).unwrap();
        });
        result.recv_timeout(Duration::from_secs(1)).expect("independent task completes while slow intake remains blocked");
        worker.join().unwrap();
        drop(slow_guard);
        drop(slow);
        assert!(registry.inner.lock().unwrap().admissions.contains_key("source-operation"));
        drop(repeated);
        assert!(registry.inner.lock().unwrap().admissions.is_empty());
    }

    #[test]
    fn reservations_are_bounded_and_last_cancellation_returns_only_its_slot() {
        let registry = Arc::new(HostTaskRegistry::default());
        let mut reservations = (0..TASK_LIMIT).map(|index| registry.reserve(&index.to_string(), &index.to_string(), "same-payload").unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(registry.reserve("overflow", "overflow-task", "new"), Err(CoreError::LimitExceeded)));
        let same = registry.reserve("0", "0", "same-payload").unwrap();
        let first = reservations.remove(0);
        drop(first);
        assert!(matches!(registry.reserve("overflow", "overflow-task", "new"), Err(CoreError::LimitExceeded)));
        drop(same);
        let replacement = registry.reserve("overflow", "overflow-task", "new").unwrap();
        assert_eq!(occupied(&registry.inner.lock().unwrap()), TASK_LIMIT);
        drop(replacement);
        drop(reservations);
        assert_eq!(occupied(&registry.inner.lock().unwrap()), 0);
    }
}
