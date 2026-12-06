// Terminal ownership for one captured App. This is not a task scheduler.
use super::{DesktopInterconnectState, appearance_transport, control_pool_adapter};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use crate::auth::{AuthenticatedInterconnectScope, AuthenticatedNativeIdentityContext};
use yichen_contracts::{TransferManagementRequest, TransferReceiverCommitAcceptance, UnifiedTransferIdentity};

pub(super) struct RegisteredSourceWork {
    activity: Arc<(Mutex<usize>, Condvar)>,
    maintenance_slot: Option<Arc<AtomicBool>>,
    continuation: Arc<ContinuationState>,
    tail: Option<Box<dyn Send + Sync>>,
}

#[derive(Default)]
struct ContinuationState {
    binding: Mutex<Option<ContinuationBinding>>,
}
struct ContinuationBinding {
    epoch: String,
    native: AuthenticatedNativeIdentityContext,
    identity: UnifiedTransferIdentity,
    acceptance: Option<TransferReceiverCommitAcceptance>,
}
/// Weak proof of one actually registered worker, not an authorization lease.
/// The registry's owning token survives the closure until its actual join.
#[derive(Clone)]
pub(super) struct SourceWorkContinuation {
    activity: Weak<(Mutex<usize>, Condvar)>,
    state: Weak<ContinuationState>,
}

impl SourceWorkContinuation {
    pub(super) fn bind(&self, scope: &AuthenticatedInterconnectScope, identity: &UnifiedTransferIdentity)
        -> Result<(), &'static str> {
        identity.validate().map_err(|_| "transfer.invalid_request")?;
        let state = self.state.upgrade().ok_or("interconnect.runtime_stopped")?;
        let mut binding = state.binding.lock().map_err(|_| "interconnect.runtime_unavailable")?;
        if let Some(old) = binding.as_ref() {
            if old.identity != *identity || old.epoch != scope.epoch || old.native != scope.native {
                return Err("remote.request_context_changed");
            }
        } else {
            *binding = Some(ContinuationBinding { epoch: scope.epoch.clone(), native: scope.native.clone(),
                identity: identity.clone(), acceptance: None });
        }
        Ok(())
    }
    pub(super) fn record_acceptance(&self, acceptance: &TransferReceiverCommitAcceptance) -> Result<(), &'static str> {
        acceptance.validate().map_err(|_| "remote.response_invalid")?;
        let state = self.state.upgrade().ok_or("interconnect.runtime_stopped")?;
        let mut binding = state.binding.lock().map_err(|_| "interconnect.runtime_unavailable")?;
        let binding = binding.as_mut().ok_or("remote.request_context_changed")?;
        if acceptance.claims.descriptor.identity != binding.identity
            || !matches!(&acceptance.claims.context.actor, yichen_contracts::TransferActor::ServerMember { device_id, .. }
                if device_id == &binding.native.device_id)
            || binding.acceptance.as_ref().is_some_and(|old| old != acceptance) {
            return Err("remote.response_binding_invalid");
        }
        binding.acceptance = Some(acceptance.clone());
        Ok(())
    }

    pub(super) fn validate(&self, runtime: &DesktopInterconnectState, scope: &AuthenticatedInterconnectScope,
        action: &TransferManagementRequest) -> Result<(), &'static str> {
        let activity = self.activity.upgrade().ok_or("interconnect.runtime_stopped")?;
        if !Arc::ptr_eq(&activity, &runtime.owned_source_activity) { return Err("interconnect.runtime_stopped"); }
        let state = self.state.upgrade().ok_or("interconnect.runtime_stopped")?;
        let binding = state.binding.lock().map_err(|_| "interconnect.runtime_unavailable")?;
        let binding = binding.as_ref().ok_or("remote.request_context_changed")?;
        if binding.epoch != scope.epoch || binding.native != scope.native { return Err("remote.request_context_changed"); }
        let valid = match action {
            TransferManagementRequest::Query { identity } => *identity == binding.identity,
            TransferManagementRequest::Pause { identity, .. } => *identity == binding.identity && binding.acceptance.is_none(),
            TransferManagementRequest::ReceiverReceipt { proof } => proof.validate().is_ok()
                && proof.claims.receipt.identity == binding.identity
                && binding.acceptance.as_ref() == Some(&proof.claims.acceptance),
            _ => false,
        };
        if !valid { return Err("interconnect.runtime_stopped"); }
        Ok(())
    }
}

pub(super) struct OwnedSourceWorker {
    pub(super) worker: JoinHandle<()>,
    activity: RegisteredSourceWork,
}

impl RegisteredSourceWork {
    pub(super) fn belongs_to(&self, runtime: &DesktopInterconnectState) -> bool {
        Arc::ptr_eq(&self.activity, &runtime.owned_source_activity)
    }
    pub(super) fn continuation(&self, scope: &AuthenticatedInterconnectScope, identity: &UnifiedTransferIdentity)
        -> Result<SourceWorkContinuation, &'static str> {
        let witness = self.continuation_witness();
        witness.bind(scope, identity)?;
        Ok(witness)
    }
    pub(super) fn continuation_witness(&self) -> SourceWorkContinuation {
        // An unbound witness permits nothing. Trusted composition binds only
        // the verified original task, before using any terminal continuation.
        SourceWorkContinuation { activity: Arc::downgrade(&self.activity), state: Arc::downgrade(&self.continuation) }
    }
    pub(super) fn hold_tail(mut self, tail: impl Send + Sync + 'static) -> Self {
        self.tail = Some(Box::new(tail));
        self
    }
}

impl Drop for RegisteredSourceWork {
    fn drop(&mut self) {
        let mut count = self.activity.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *count = count.saturating_sub(1);
        if let Some(slot) = &self.maintenance_slot { slot.store(false, Ordering::Release); }
        self.activity.1.notify_all();
    }
}

pub(super) fn register_host_request(app: Option<&AppHandle>) -> Result<Option<RegisteredSourceWork>, &'static str> {
    app.map(|app| app.state::<DesktopInterconnectState>().register_owned_source_work()).transpose()
}

impl DesktopInterconnectState {
    pub fn shutdown(&self) -> Result<(), &'static str> {
        self.shutdown_before(self.terminal_deadline()?)
    }

    pub(crate) fn terminal_deadline(&self) -> Result<Instant, &'static str> {
        let timeout = Duration::from_secs(5);
        #[cfg(test)]
        let timeout = self.terminal_test_budget.lock().map_err(|_| "interconnect.runtime_unavailable")?.unwrap_or(timeout);
        Ok(Instant::now() + timeout)
    }

    pub(crate) fn shutdown_before(&self, deadline: Instant) -> Result<(), &'static str> {
        let started = Instant::now();
        control_pool_adapter::stop_reaper(self);
        crate::interconnect_debug::record("interconnect.shutdown.admission_closed", None, started.elapsed().as_millis() as u64, None, None);
        appearance_transport::discard_pending_for_app(self);
        loop {
            self.join_finished_background_workers()?;
            Self::join_finished_source_workers(&self.owned_source_workers)?;
            let Some(pending_stage) = self.stop_terminal_listeners_if_finished()? else { break; };
            if Instant::now() >= deadline {
                crate::interconnect_debug::record(pending_stage, Some("interconnect.background_shutdown_pending"),
                    started.elapsed().as_millis() as u64, None, None);
                return Err("interconnect.background_shutdown_pending");
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.drain_owned_source_work(deadline.saturating_duration_since(Instant::now()))?;
        let cleared_pdi = self.pdi_client.clear();
        self.app_handle.lock().map_err(|_| "interconnect.runtime_unavailable")?.take();
        cleared_pdi
    }

    fn stop_terminal_listeners_if_finished(&self) -> Result<Option<&'static str>, &'static str> {
        let (mut personal, mut server) = {
            let _personal = match self.personal_operation.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(Some("interconnect.shutdown.wait.personal_operation")),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            let _server = match self.server_operation.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(Some("interconnect.shutdown.wait.server_operation")),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            let mut inner = match self.inner.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(Some("interconnect.shutdown.wait.runtime_state")),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            let activity = match self.owned_source_activity.0.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(Some("interconnect.shutdown.wait.activity_lock")),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            if *activity != 0 { return Ok(Some("interconnect.shutdown.wait.source_activity")); }
            let workers = match self.background_workers.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(Some("interconnect.shutdown.wait.background_lock")),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            if !workers.is_empty() { return Ok(Some("interconnect.shutdown.wait.background_workers")); }
            // Stop rejects new registration first. Accepted work still needs
            // the actual listening source for its current domain/A1 fences.
            if let Some(listener) = &mut inner.personal
                && !listener.handle.stop.load(Ordering::Acquire) { listener.handle.signal_stop(); }
            if let Some(listener) = &mut inner.server
                && !listener.handle.stop.load(Ordering::Acquire) { listener.handle.signal_stop(); }
            if inner.personal.as_ref().is_some_and(|listener| listener.handle.thread.as_ref().is_some_and(|worker| !worker.is_finished())) {
                return Ok(Some("interconnect.shutdown.wait.personal_listener"));
            }
            if inner.server.as_ref().is_some_and(|listener| listener.handle.thread.as_ref().is_some_and(|worker| !worker.is_finished())) {
                return Ok(Some("interconnect.shutdown.wait.server_listener"));
            }
            inner.personal_error = None;
            inner.server_error = None;
            inner.server_restore_generation = inner.server_restore_generation.wrapping_add(1).max(1);
            inner.server_restore_in_progress = false;
            (inner.personal.take(), inner.server.take())
        };
        // Keep typed owners until callbacks and registered source work end.
        // Finished threads are joined without App, operation or business locks.
        for handle in [personal.as_mut().map(|owner| &mut owner.handle), server.as_mut().map(|owner| &mut owner.handle)].into_iter().flatten() {
            if let Some(worker) = handle.thread.take() { let _ = worker.join(); }
        }
        Ok(None)
    }

    pub(super) fn register_owned_source_work(&self) -> Result<RegisteredSourceWork, &'static str> {
        let mut count = self.owned_source_activity.0.lock().map_err(|_| "interconnect.runtime_unavailable")?;
        if self.keepalive_stopped.load(Ordering::Acquire) { return Err("interconnect.runtime_stopped"); }
        *count = count.checked_add(1).ok_or("interconnect.runtime_unavailable")?;
        Ok(RegisteredSourceWork { activity: self.owned_source_activity.clone(), maintenance_slot: None,
            continuation: Arc::new(ContinuationState::default()), tail: None })
    }

    pub(super) fn try_register_transfer_maintenance(&self) -> Result<Option<RegisteredSourceWork>, &'static str> {
        let mut count = match self.owned_source_activity.0.try_lock() {
            Ok(count) => count,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(_) => return Err("interconnect.runtime_unavailable"),
        };
        if self.keepalive_stopped.load(Ordering::Acquire) { return Err("interconnect.runtime_stopped"); }
        if self.transfer_maintenance_active.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Ok(None);
        }
        let Some(next) = count.checked_add(1) else {
            self.transfer_maintenance_active.store(false, Ordering::Release);
            return Err("interconnect.runtime_unavailable");
        };
        *count = next;
        Ok(Some(RegisteredSourceWork { activity: self.owned_source_activity.clone(),
            maintenance_slot: Some(self.transfer_maintenance_active.clone()),
            continuation: Arc::new(ContinuationState::default()), tail: None }))
    }

    pub(super) fn drain_owned_source_work(&self, timeout: Duration) -> Result<(), &'static str> {
        let deadline = Instant::now() + timeout;
        loop {
            Self::join_finished_source_workers(&self.owned_source_workers)?;
            let count = self.owned_source_activity.0.lock().map_err(|_| "interconnect.runtime_unavailable")?;
            if *count == 0 { return Ok(()); }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err("interconnect.background_shutdown_pending"); }
            drop(self.owned_source_activity.1.wait_timeout(count, remaining.min(Duration::from_millis(10)))
                .map_err(|_| "interconnect.runtime_unavailable")?);
        }
    }

    pub(super) fn spawn_owned_source_worker(&self, activity: RegisteredSourceWork, operation: impl FnOnce() + Send + 'static)
        -> Result<(), &'static str> {
        if !activity.belongs_to(self) { return Err("interconnect.runtime_unavailable"); }
        // Admission holds only activity; stop releases it before this registry.
        // No worker takes the registry, and joining never holds either lock.
        let mut workers = self.owned_source_workers.lock().map_err(|_| "interconnect.runtime_unavailable")?;
        let worker = thread::Builder::new().name("transfer-verify-commit".into()).spawn(operation)
            .map_err(|_| "interconnect.runtime_unavailable")?;
        workers.push(OwnedSourceWorker { worker, activity });
        Ok(())
    }

    pub(super) fn try_spawn_transfer_maintenance(&self, activity: RegisteredSourceWork,
        operation: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.try_spawn_transfer_maintenance_with(activity, operation, super::create_listener_thread)
    }

    fn try_spawn_transfer_maintenance_with(&self, activity: RegisteredSourceWork,
        operation: impl FnOnce() + Send + 'static, factory: super::ListenerThreadFactory) -> Result<(), &'static str> {
        if !activity.belongs_to(self) || activity.maintenance_slot.as_ref()
            .is_none_or(|slot| !Arc::ptr_eq(slot, &self.transfer_maintenance_active)) {
            return Err("interconnect.runtime_unavailable");
        }
        let mut workers = self.owned_source_workers.try_lock().map_err(|_| "interconnect.runtime_unavailable")?;
        let worker = factory("transfer-maintenance", Box::new(operation)).map_err(|_| "interconnect.runtime_unavailable")?;
        // The slot lives in the registry, not the closure. Only an actual join
        // (or a spawn failure with no worker) releases this admission token.
        workers.push(OwnedSourceWorker { worker, activity });
        Ok(())
    }

    pub(super) fn join_finished_source_workers(workers: &Mutex<Vec<OwnedSourceWorker>>) -> Result<bool, &'static str> {
        let (completed, drained) = {
            let mut workers = match workers.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            let mut completed = Vec::new();
            let mut index = 0;
            while index < workers.len() {
                if workers[index].worker.is_finished() { completed.push(workers.swap_remove(index)); }
                else { index += 1; }
            }
            (completed, workers.is_empty())
        };
        for OwnedSourceWorker { worker, activity } in completed {
            if worker.join().is_err() {
                crate::interconnect_debug::record("interconnect.source_worker", Some("interconnect.background_worker_failed"), 0, None, None);
            }
            // The actual thread, PG lease and all result processing have ended.
            drop(activity);
        }
        Ok(drained)
    }

    fn join_finished_background_workers(&self) -> Result<bool, &'static str> {
        let (completed, drained) = {
            let mut workers = match self.background_workers.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
                Err(_) => return Err("interconnect.runtime_unavailable"),
            };
            let mut completed = Vec::new();
            let mut index = 0;
            while index < workers.len() {
                workers[index].thread().unpark();
                if workers[index].is_finished() { completed.push(workers.swap_remove(index)); }
                else { index += 1; }
            }
            (completed, workers.is_empty())
        };
        for worker in completed {
            if worker.join().is_err() {
                crate::interconnect_debug::record("interconnect.shutdown", Some("interconnect.background_worker_failed"), 0, None, None);
            }
        }
        Ok(drained)
    }

    #[cfg(test)]
    fn join_background_workers(&self, timeout: Duration) -> Result<(), &'static str> {
        let deadline = Instant::now() + timeout;
        while !self.join_finished_background_workers()? {
            if Instant::now() >= deadline { return Err("interconnect.background_shutdown_pending"); }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

impl Drop for DesktopInterconnectState {
    fn drop(&mut self) { let _ = self.shutdown(); }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_shutdown_retains_pending_owned_worker_and_joins_after_inflight_work() {
        let state = DesktopInterconnectState::default();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_in_worker = calls.clone();
        let stopped = state.keepalive_stopped.clone();
        let (started, ready) = std::sync::mpsc::channel();
        let (release, inflight) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            calls_in_worker.fetch_add(1, Ordering::AcqRel);
            started.send(()).unwrap();
            let _ = inflight.recv();
            if !stopped.load(Ordering::Acquire) { calls_in_worker.fetch_add(1, Ordering::AcqRel); }
        });
        state.background_workers.lock().unwrap().push(worker);
        ready.recv_timeout(Duration::from_secs(1)).unwrap();
        control_pool_adapter::stop_reaper(&state);
        assert_eq!(state.join_background_workers(Duration::from_millis(20)), Err("interconnect.background_shutdown_pending"));
        assert_eq!(state.background_workers.lock().unwrap().len(), 1);
        release.send(()).unwrap();
        state.shutdown().unwrap();
        assert!(state.background_workers.lock().unwrap().is_empty());
        assert_eq!(calls.load(Ordering::Acquire), 1, "a stopped worker cannot start another source/PG operation");
    }

    #[test]
    fn terminal_shutdown_drains_registered_appearance_work_only_for_its_app() {
        let state = DesktopInterconnectState::default();
        let other = DesktopInterconnectState::default();
        let registered = state.register_owned_source_work().unwrap();
        let other_registered = other.register_owned_source_work().unwrap();
        assert!(registered.belongs_to(&state));
        assert!(!registered.belongs_to(&other));
        control_pool_adapter::stop_reaper(&state);
        assert_eq!(state.register_owned_source_work().err(), Some("interconnect.runtime_stopped"));
        assert_eq!(state.drain_owned_source_work(Duration::from_millis(20)), Err("interconnect.background_shutdown_pending"));
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 1);
        assert!(!other.keepalive_stopped.load(Ordering::Acquire));
        let next_other = other.register_owned_source_work().unwrap();
        drop(registered);
        state.shutdown().unwrap();
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 0);
        assert_eq!(*other.owned_source_activity.0.lock().unwrap(), 2);
        drop(other_registered);
        drop(next_other);
        other.shutdown().unwrap();
    }

    #[test]
    fn terminal_shutdown_diagnostics_name_the_blocking_owner_without_reopening_admission() {
        let state = DesktopInterconnectState::default();
        let verify = |stage: &str| {
            let (result, output) = crate::interconnect_debug::capture_records(||
                state.shutdown_before(Instant::now()));
            assert_eq!(result, Err("interconnect.background_shutdown_pending"));
            let export: serde_json::Value = serde_json::from_str(&output).unwrap();
            let records = export["records"].as_array().unwrap();
            assert!(records.iter().any(|record| record["stage"] == stage
                && record["code"] == "interconnect.background_shutdown_pending"), "{output}");
            assert!(state.keepalive_stopped.load(Ordering::Acquire));
            assert_eq!(state.register_owned_source_work().err(), Some("interconnect.runtime_stopped"));
        };
        let personal = state.personal_operation.lock().unwrap();
        verify("interconnect.shutdown.wait.personal_operation");
        drop(personal);
        let server = state.server_operation.lock().unwrap();
        verify("interconnect.shutdown.wait.server_operation");
        drop(server);
        let runtime = state.inner.lock().unwrap();
        verify("interconnect.shutdown.wait.runtime_state");
        drop(runtime);
        state.shutdown().unwrap();

        let state = DesktopInterconnectState::default();
        let work = state.register_owned_source_work().unwrap();
        let (result, output) = crate::interconnect_debug::capture_records(|| state.shutdown_before(Instant::now()));
        assert_eq!(result, Err("interconnect.background_shutdown_pending"));
        assert!(output.contains("interconnect.shutdown.wait.source_activity"));
        drop(work);
        state.shutdown().unwrap();
    }

    #[test]
    fn terminal_shutdown_joins_source_thread_before_releasing_registered_activity() {
        let state = DesktopInterconnectState::default();
        let (entered, running) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        state.spawn_owned_source_worker(state.register_owned_source_work().unwrap(), move || {
            entered.send(()).unwrap();
            let _ = blocked.recv();
        }).unwrap();
        running.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(state.shutdown_before(Instant::now() + Duration::from_millis(20)), Err("interconnect.background_shutdown_pending"));
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 1);
        assert_eq!(state.owned_source_workers.lock().unwrap().len(), 1);
        release.send(()).unwrap();
        state.shutdown().unwrap();
        assert!(state.owned_source_workers.lock().unwrap().is_empty());
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 0);
    }

    #[test]
    fn blocked_maintenance_dispatch_keeps_one_slot_through_actual_join_and_terminal_pending() {
        struct RealTail {
            entered: std::sync::mpsc::Sender<()>,
            release: std::sync::mpsc::Receiver<()>,
        }
        impl Drop for RealTail {
            fn drop(&mut self) { let _ = self.entered.send(()); let _ = self.release.recv(); }
        }
        let state = DesktopInterconnectState::default();
        let other = DesktopInterconnectState::default();
        let (entered, running) = std::sync::mpsc::channel();
        let (release_body, blocked_body) = std::sync::mpsc::channel();
        let (tail_entered, tail_running) = std::sync::mpsc::channel();
        let (release_tail, blocked_tail) = std::sync::mpsc::channel();
        let activity = state.try_register_transfer_maintenance().unwrap().unwrap();
        state.try_spawn_transfer_maintenance(activity, move || {
            let _tail = RealTail { entered: tail_entered, release: blocked_tail };
            let _ = entered.send(());
            let _ = blocked_body.recv();
        }).unwrap();
        running.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(state.try_register_transfer_maintenance().unwrap().is_none());
        // A blocked maintenance operation is never called on this dispatch
        // thread. Ordinary connection work retains its own admission.
        drop(state.register_owned_source_work().unwrap());
        drop(other.try_register_transfer_maintenance().unwrap().unwrap());
        release_body.send(()).unwrap();
        tail_running.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(state.transfer_maintenance_active.load(Ordering::Acquire));
        assert!(state.try_register_transfer_maintenance().unwrap().is_none());
        assert_eq!(state.shutdown_before(Instant::now() + Duration::from_millis(20)), Err("interconnect.background_shutdown_pending"));
        assert_eq!(state.try_register_transfer_maintenance().err(), Some("interconnect.runtime_stopped"));
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 1);
        assert_eq!(state.owned_source_workers.lock().unwrap().len(), 1);
        release_tail.send(()).unwrap();
        state.shutdown().unwrap();
        assert!(!state.transfer_maintenance_active.load(Ordering::Acquire));
        assert!(state.owned_source_workers.lock().unwrap().is_empty());
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 0);
        assert!(!other.keepalive_stopped.load(Ordering::Acquire));
    }

    #[test]
    fn maintenance_spawn_failure_or_busy_registry_returns_its_exact_slot_without_a_worker() {
        fn fail(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>> {
            Err(std::io::Error::other("synthetic thread creation refusal"))
        }
        let state = DesktopInterconnectState::default();
        let activity = state.try_register_transfer_maintenance().unwrap().unwrap();
        assert_eq!(state.try_spawn_transfer_maintenance_with(activity, || panic!("not spawned"), fail), Err("interconnect.runtime_unavailable"));
        assert!(!state.transfer_maintenance_active.load(Ordering::Acquire));
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 0);
        let registry = state.owned_source_workers.lock().unwrap();
        let activity = state.try_register_transfer_maintenance().unwrap().unwrap();
        assert_eq!(state.try_spawn_transfer_maintenance(activity, || panic!("not spawned")), Err("interconnect.runtime_unavailable"));
        assert!(registry.is_empty());
        assert!(!state.transfer_maintenance_active.load(Ordering::Acquire));
        assert_eq!(*state.owned_source_activity.0.lock().unwrap(), 0);
        drop(registry);
        drop(state.try_register_transfer_maintenance().unwrap().unwrap());
    }

}

#[cfg(test)]
#[path = "interconnect_terminal_admission_tests.rs"]
mod admission_tests;
