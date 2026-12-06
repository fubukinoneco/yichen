use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use yichen_contracts::RemoteWireRequest;
use yichen_interconnect::client::*;

use crate::{FeedbackStage, maintenance_schedule::Schedule, state::{ConnectionStatus, RemoteClient, Scope}};

pub struct ClientMaintenance {
    client: RemoteClient,
    stopped: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

struct Worker { workspace: String, revision: String, handle: JoinHandle<()> }

impl ClientMaintenance {
    pub fn stop(mut self) { self.join(); }
    fn join(&mut self) {
        let _ = self.client.retire();
        let (stop, changed) = &*self.stopped;
        *stop.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        changed.notify_all();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}
impl Drop for ClientMaintenance { fn drop(&mut self) { self.join(); } }

impl RemoteClient {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn start_maintenance(&self, config: crate::ReceiverMaintenanceConfig) -> Result<ClientMaintenance, &'static str> {
        self.start_maintenance_inner(Some(config))
    }

    #[cfg(all(windows, feature = "owned-consumer-fixture"))]
    pub fn start_maintenance_without_receiver_bootstrap_for_fixture(&self) -> Result<ClientMaintenance, &'static str> {
        self.start_maintenance_inner(None)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn start_maintenance_inner(&self, receiver_config: Option<crate::ReceiverMaintenanceConfig>) -> Result<ClientMaintenance, &'static str> {
        let client = self.clone();
        {
            let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            if inner.stopped || inner.maintenance_started { return Err("client.maintenance_unavailable"); }
            inner.maintenance_started = true;
        }
        let stopped = Arc::new((Mutex::new(false), Condvar::new()));
        let control = stopped.clone();
        let worker = thread::Builder::new().name("remote-client-maintenance".into()).spawn(move || {
            let origin = Instant::now();
            let mut schedule = Schedule::default();
            let mut workers: Vec<Worker> = Vec::new();
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            let mut receivers = crate::native_files::receiver_retirement::NativeReceiverMaintenance::new(
                unix_time_ms().unwrap_or(0), receiver_config);
            loop {
                let (stop, changed) = &*control;
                let guard = stop.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if *guard { break; }
                let (guard, _) = changed.wait_timeout(guard, Duration::from_millis(500))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if *guard { break; }
                drop(guard);
                client.core.pool.reap_idle();
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                client.core.native_file_picker.prune();
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                let _ = client.core.native_file_owner.drain_binary_until(Instant::now() + Duration::from_millis(20));
                let now = origin.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                let mut index = 0;
                while index < workers.len() {
                    if workers[index].handle.is_finished() {
                        let worker = workers.swap_remove(index);
                        let _ = worker.handle.join();
                        schedule.complete(&worker.workspace, &worker.revision, now);
                    } else { index += 1; }
                }
                let sources = client.maintenance_sources().unwrap_or_default();
                // Retired jobs keep their physical slot until their actual handle joins.
                let capacity = 4usize.saturating_sub(workers.len());
                for (workspace, revision) in schedule.select(now, &sources, capacity) {
                    let scope = match client.scope(&workspace) {
                        Ok(scope) if scope.source_revision == revision => scope,
                        _ => { schedule.complete(&workspace, &revision, now); continue; }
                    };
                    let work_client = client.clone();
                    match thread::Builder::new().name("remote-client-keepalive".into())
                        .spawn(move || { let _ = work_client.keepalive_scope(&scope); }) {
                        Ok(handle) => workers.push(Worker { workspace, revision, handle }),
                        Err(_) => schedule.complete(&workspace, &revision, now),
                    }
                }
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                receivers.turn(&client, now);
            }
            client.core.pool.clear();
            for worker in workers { let _ = worker.handle.join(); }
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            receivers.join();
        });
        let worker = match worker {
            Ok(worker) => worker,
            Err(_) => {
                self.core.inner.lock().map_err(|_| "client.state_unavailable")?.maintenance_started = false;
                return Err("client.maintenance_unavailable");
            }
        };
        Ok(ClientMaintenance { client: self.clone(), stopped, worker: Some(worker) })
    }

    fn maintenance_sources(&self) -> Result<Vec<(String, String)>, &'static str> {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            if inner.stopped { return Err("client.stopped"); }
            Ok(inner.sources.summaries().into_iter().filter(|source|
                matches!(source.status, ConnectionStatus::Connected | ConnectionStatus::Offline))
                .map(|source| (source.workspace_id, source.source_revision)).collect())
    }

    /// View mounting does not start/stop this native intent owner.
    pub fn keepalive_once(&self, workspace: &str) -> Result<(), ClientError> {
        self.keepalive_scope(&self.scope(workspace)?)
    }

    fn keepalive_scope(&self, scope: &Scope) -> Result<(), ClientError> {
            let _work = self.admit()?;
            let workspace = &scope.workspace_id;
            let started = Instant::now();
            let deadline = started.checked_add(Duration::from_secs(30)).ok_or("remote.request_timeout")?;
            let result = read_with_reauthentication(
                || self.authenticated_session_until(scope, None, Some(deadline)),
                |session| {
                    crate::authentication::check_network_deadline(Some(deadline))?;
                    let request = keepalive_request(session, unix_time_ms()?)?;
                    let mut connection = self.checkout_until(scope, session, Some(deadline))?;
                    let wire = RemoteWireRequest::Session { request: Box::new(request.clone()) };
                    let response = exchange_raw_observed(&mut connection, &wire, &random_hex::<16>()?, &mut |event| {
                        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                        self.observe_receiver_workspace_transport_failure(scope, Some(session), event);
                    })?;
                    keepalive_result(&request, response, session)?;
                    let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
                    Self::check_locked(&inner, scope)?;
                    let at = unix_time_ms()?;
                    self.core.sessions.mark_success(session, at)?;
                    if let Some(source) = inner.sources.get_mut(&workspace) { source.status = ConnectionStatus::Connected; }
                    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                    if let Some(fact) = Self::receiver_reconnect_success_locked(&inner, scope, session, at) {
                        self.core.native_file_owner.receiver_reconnects().note(fact);
                    }
                    connection.finish_success();
                    Ok(())
                },
                |session| { self.check(scope)?; if self.core.sessions.invalidate_if_current(session)? { self.core.pool.invalidate_source(workspace); } Ok(()) },
            );
            if let Err(error) = &result { self.record_failure(scope, error.code()); }
            self.core.diagnostics.record(FeedbackStage::Keepalive, result.as_ref().map(|_| ()).map_err(|error| error.code()),
                started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
            result
    }

    pub(crate) fn retire(&self) -> Result<(), &'static str> {
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        inner.stopped = true;
        inner.identity = None;
        self.core.sessions.clear()?;
        self.core.pool.clear();
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.clear_unused();
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.pixel_cache.sources.retire().map_err(|error| error.code())?;
        Ok(())
    }

    /// Stops new work; pending is not falsely described as a successful native join.
    pub fn shutdown(&self) -> Result<(), &'static str> {
        let deadline = Instant::now() + Duration::from_secs(20);
        self.retire()?;
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_owner.stop_bulk_admission();
        let (pending, changed) = &*self.core.pending;
        loop {
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            let _ = self.core.native_file_owner.drain_binary_until(
                deadline.min(Instant::now() + Duration::from_millis(50)));
            let count = pending.lock().map_err(|_| "client.state_unavailable")?;
            if *count == 0 { break; }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err("client.shutdown_pending"); }
            // Late tails must get another drain turn before their original
            // work permit can leave the existing pending counter.
            let (count, _) = changed.wait_timeout(count, remaining.min(Duration::from_millis(50)))
                .map_err(|_| "client.state_unavailable")?;
            drop(count);
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if !self.core.native_file_owner.shutdown_until(deadline) { return Err("client.shutdown_pending"); }
        Ok(())
    }
}
