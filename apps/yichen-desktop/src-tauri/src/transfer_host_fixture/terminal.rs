// Deterministic actual callback and canonical-worker terminal barriers.
use super::*;

struct OwnedReadProbe(Option<JoinHandle<()>>);
impl Drop for OwnedReadProbe {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() { let _ = worker.join(); }
    }
}

struct TerminalTestBudget<'a>(&'a DesktopInterconnectState);
impl Drop for TerminalTestBudget<'_> {
    fn drop(&mut self) {
        if let Ok(mut budget) = self.0.terminal_test_budget.lock() { *budget = None; }
    }
}

pub(super) fn terminal_pending_retains_real_callback_owner_and_postgres(host: &NativeApp, context: &Arc<ServerHostContext>) {
    use yichen_contracts::{DesktopExitConfirmRequest, DesktopExitPlanRequest, SystemActivitySnapshot};
    let postgres = host.app.state::<DesktopPostgresState>();
    let identity = host.app.state::<DesktopIdentityState>();
    let mut blocker = postgres.connect_primary_server_database(&identity).unwrap();
    let blocker_pid: i32 = blocker.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    // The probe owner is declared before the lock transaction, so an error
    // releases the synthetic lock before joining its real network caller.
    let mut probe = OwnedReadProbe(None);
    let mut blocked = blocker.transaction().unwrap();
    blocked.batch_execute("LOCK TABLE yichen_server.registration_policy IN ACCESS EXCLUSIVE MODE").unwrap();
    let license = context.license.clone();
    probe.0 = Some(thread::spawn(move || { let _ = prepare_server_join(&license); }));
    let mut observer = postgres.connect_primary_server_database(&identity).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let waiting: bool = observer.query_one("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
            &[&blocker_pid]).unwrap().get(0);
        if waiting { break; }
        assert!(Instant::now() < deadline, "the licensed native-control callback must reach the owned PG lock");
        thread::sleep(Duration::from_millis(10));
    }
    let lifecycle = host.app.state::<crate::lifecycle::DesktopLifecycleState>();
    let runtime = host.app.state::<DesktopInterconnectState>();
    assert!(runtime.terminal_test_budget.lock().unwrap().replace(Duration::from_millis(100)).is_none());
    let budget = TerminalTestBudget(runtime.inner());
    let plan_request = || test_command(crate::lifecycle::EXIT_PLAN_COMMAND, "host-pending-exit-plan", DesktopExitPlanRequest {});
    let CommandOutcome::Succeeded { data: plan } = lifecycle.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome
        else { panic!("synthetic terminal plan"); };
    let started = Instant::now();
    let response = tauri::async_runtime::block_on(crate::desktop_exit_confirm(host.app.handle().clone(),
        test_command(crate::lifecycle::EXIT_CONFIRM_COMMAND, "host-pending-exit-confirm",
            DesktopExitConfirmRequest { confirmation:plan.confirmation.clone() }))).unwrap();
    let elapsed = started.elapsed();
    let CommandOutcome::Failed { error } = response.outcome else { panic!("an in-flight callback cannot approve terminal exit"); };
    assert_eq!(error.code, "interconnect.background_shutdown_pending");
    assert!(elapsed < Duration::from_secs(1), "the 100ms algorithm budget cannot wait for the PG callback timeout: {elapsed:?}");
    assert!(!lifecycle.exit_approved());
    {
        let inner = runtime.inner.lock().unwrap();
        let retained = inner.server.as_ref().unwrap();
        assert!(Arc::ptr_eq(&retained.context, context));
        assert!(!retained.handle.thread.as_ref().unwrap().is_finished());
    }
    assert!(runtime.app_handle().is_ok());
    assert!(host.postgres_cluster.join("postmaster.pid").exists(), "pending terminal preparation must not stop its PG owner");
    let CommandOutcome::Succeeded { data: retry } = lifecycle.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome
        else { panic!("a fresh plan is allowed after pending"); };
    assert_ne!(retry.confirmation.plan_id, plan.confirmation.plan_id);
    blocked.commit().unwrap();
    if let Some(worker) = probe.0.take() { worker.join().unwrap(); }
    drop(budget);
    runtime.shutdown().unwrap();
    assert!(runtime.inner.lock().unwrap().server.is_none());
    assert!(runtime.background_workers.lock().unwrap().is_empty());
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0);
    assert!(runtime.app_handle().is_err());
    println!("licensed callback terminal pending/retry passed; algorithm_budget_ms=100 actual_pending_ms={}; retry uses production 5s budget", elapsed.as_millis());
}

pub(super) fn terminal_during_canonical_finish(host: &NativeApp, member: &NativeApp, known: &mut KnownWorkspaceConnection,
    context: &Arc<ServerHostContext>, ready: &yichen_contracts::TransferTaskStatus, session: &yichen_contracts::ServerSessionEstablished) {
    let source = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let runtime = host.app.state::<DesktopInterconnectState>();
    let postgres = host.app.state::<DesktopPostgresState>();
    let lease_probe = postgres.connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap();
    let (entered, running) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    source.set_verify_commit_barrier(Arc::new(VerifyCommitTestBarrier { entered, release:Mutex::new(blocked) }));
    member.action(known, Action::FinishUpload { identity:ready.identity.clone(), expected_revision:ready.revision }).unwrap();
    running.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 1);
    assert_eq!(runtime.owned_source_workers.lock().unwrap().len(), 1);
    assert_eq!(member.action(known, Action::FinishUpload { identity:ready.identity.clone(), expected_revision:ready.revision }).unwrap_err(),
        "transfer.conflict", "the held canonical PG worker lease rejects a second actual FinishUpload");
    assert_eq!(runtime.owned_source_workers.lock().unwrap().len(), 1);
    assert!(runtime.terminal_test_budget.lock().unwrap().replace(Duration::from_millis(100)).is_none());
    let budget = TerminalTestBudget(runtime.inner());
    assert_eq!(runtime.shutdown(), Err("interconnect.background_shutdown_pending"));
    assert!(runtime.server_snapshot().unwrap().is_available(), "the accepted worker retains its actual listening source");
    assert!(!runtime.owned_source_workers.lock().unwrap()[0].worker.is_finished());
    assert_eq!(runtime.shutdown(), Err("interconnect.background_shutdown_pending"),
        "terminal must not stop the actual source before the independent canonical worker finishes");
    assert!(runtime.background_workers.lock().unwrap().is_empty());
    {
        let inner = runtime.inner.lock().unwrap();
        let retained = inner.server.as_ref().unwrap();
        assert!(Arc::ptr_eq(&retained.context, context));
        assert_eq!(retained.handle.state(), LISTENER_LISTENING);
        assert!(!retained.handle.stop.load(Ordering::Acquire));
        assert!(!retained.handle.thread.as_ref().unwrap().is_finished());
    }
    assert!(runtime.app_handle().is_ok());
    assert!(host.postgres_cluster.join("postmaster.pid").exists());
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 1);
    assert_eq!(runtime.owned_source_workers.lock().unwrap().len(), 1);
    assert_eq!(source.manage(session, Action::FinishUpload { identity:ready.identity.clone(), expected_revision:ready.revision },
        ipc::unix_time_ms().unwrap()).unwrap_err(), yichen_transfer::core::CoreError::Revoked);
    assert_eq!(source.manage(session, Action::Query { identity:ready.identity.clone() }, ipc::unix_time_ms().unwrap()).unwrap_err(),
        yichen_transfer::core::CoreError::Revoked, "direct management cannot bypass terminal admission");
    assert_eq!(yichen_interconnect::binary_data::BinaryTransferAuthority::begin_range(source.as_ref()).err(),
        Some(yichen_interconnect::binary_data::BinaryDataError::Revoked), "a new H2 range cannot bypass terminal admission");
    let request = RemoteRegistrationPolicyGet { server_id: context.license.claims.server_id.clone(), workspace_id: context.license.claims.workspace_id.clone() };
    request.validate().unwrap();
    assert_eq!(handle_server_request(&RemoteWireRequest::RegistrationPolicyGet { request: Box::new(request) }, context, "127.0.0.1").err(),
        Some("interconnect.runtime_stopped"), "an existing control connection cannot dispatch a new command");
    let independent = member.app.state::<DesktopInterconnectState>();
    assert!(!independent.keepalive_stopped.load(Ordering::Acquire));
    assert_eq!(source.manage_registered(session, Action::Query { identity:ready.identity.clone() }, ipc::unix_time_ms().unwrap(),
        independent.register_owned_source_work().unwrap()).unwrap_err(), yichen_transfer::core::CoreError::AuthorizationDenied,
        "another App's activity cannot carry an accepted host request");
    assert_eq!(*independent.owned_source_activity.0.lock().unwrap(), 0);
    release.send(()).unwrap();
    drop(budget);
    runtime.shutdown().unwrap();
    assert!(runtime.owned_source_workers.lock().unwrap().is_empty());
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0);
    assert!(runtime.inner.lock().unwrap().server.is_none());
    assert!(runtime.app_handle().is_err());
    // This connection predates terminal stop. It only observes that the
    // actual worker's original advisory lease was released after joining.
    let lease = yichen_transfer::CanonicalTransferWorkerLease::try_acquire(lease_probe, &ready.identity).unwrap();
    assert!(lease.is_some());
    drop(lease);
    println!("canonical running-worker terminal gate: deterministic barrier, 100ms test algorithm budget; no fake completion or new operation");
}
