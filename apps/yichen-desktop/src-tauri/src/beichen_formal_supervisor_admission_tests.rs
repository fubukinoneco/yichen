use super::*;
use std::cell::Cell;

fn fixture() -> (
    PathBuf,
    DesktopBeichenState,
    Arc<Mutex<BeichenSidecarManager>>,
) {
    let root = std::env::temp_dir().join(format!(
        "yichen-beichen-supervisor-{}",
        ipc::random_hex(16).unwrap()
    ));
    std::fs::create_dir(&root).unwrap();
    let layout =
        DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&root.join("Data")))
            .unwrap();
    let state = DesktopBeichenState::with_runtime_override(layout, None);
    let person_id = "1".repeat(64);
    let identity_epoch = state.bind_person(&person_id).unwrap();
    let program = root.join("program");
    std::fs::create_dir_all(program.join("_internal")).unwrap();
    let sidecar = program.join("synthetic-not-executed.exe");
    std::fs::write(&sidecar, b"synthetic fixture; never executed").unwrap();
    let manager = Arc::new(Mutex::new(
        BeichenSidecarManager::new(
            BeichenSidecarConfig::new(sidecar, program.join("_internal"), root.join("worker-data"))
                .unwrap(),
        )
        .unwrap(),
    ));
    let recovery = BeichenRecoveryCoordinator::new(&state.data_root, &person_id).unwrap();
    let writer_lease = recovery.acquire_writer_lease().unwrap();
    {
        let mut inner = state.inner.lock().unwrap();
        inner.active = Some(ActiveBeichen {
            person_id,
            identity_epoch,
            worker_generation: 7,
            repair_mode: false,
            manager: Arc::clone(&manager),
            frontend_embed_info: None,
            recovery,
            _writer_lease: writer_lease,
            prepared_generation: None,
        });
        inner.lifecycle = DesktopBeichenLifecycle::NormalReady;
        inner.next_worker_generation = 8;
    }
    (root, state, manager)
}

fn request() -> XingshiFormalHealthUpdateRequest {
    XingshiFormalHealthUpdateRequest {
        schema_version: 1,
        reporter_id: "synthetic.supervisor".to_owned(),
        observed_at_unix_ms: 1,
        ttl_seconds: 60,
        runtime_ready: false,
        worker_alive: false,
        scheduler_alive: true,
        postgres_ready: false,
        analysis_ready: false,
        backup_ready: false,
        analysis_tasks_ready: false,
        runtime_status: XingshiFormalComponentStatus::Starting,
        worker_status: XingshiFormalComponentStatus::Starting,
        scheduler_status: XingshiFormalComponentStatus::Healthy,
        postgres_status: XingshiFormalComponentStatus::Starting,
        analysis_status: XingshiFormalComponentStatus::Starting,
        message: None,
        debug_channel: None,
    }
}

#[test]
fn busy_health_admission_does_not_wait_or_replace_the_shared_worker() {
    let (root, state, manager) = fixture();
    let trace = ipc::fresh_trace().unwrap();
    let worker = manager.lock().unwrap();
    let phase = worker.snapshot().phase;
    assert_eq!(
        state.try_xingshi_formal_health_update(&trace, &request(), || false),
        Err("beichen.formal_supervisor_busy")
    );
    assert_eq!(worker.snapshot().phase, phase);
    drop(worker);
    let inner = state.inner.lock().unwrap();
    assert!(Arc::ptr_eq(
        &inner.active.as_ref().unwrap().manager,
        &manager
    ));
    assert_eq!(inner.next_worker_generation, 8);
    assert_eq!(inner.lifecycle, DesktopBeichenLifecycle::NormalReady);
    assert!(inner.incident.is_none());
    drop(inner);
    drop(manager);
    drop(state);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_stopped_health_pass_does_not_even_wait_for_state_admission() {
    let (root, state, manager) = fixture();
    let inner = state.inner.lock().unwrap();
    assert_eq!(
        state.try_xingshi_formal_health_update(&ipc::fresh_trace().unwrap(), &request(), || true),
        Err("xingshi.formal_supervisor_stopped")
    );
    drop(inner);
    drop(manager);
    drop(state);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn health_rechecks_stop_and_owner_after_acquiring_manager_before_dispatch() {
    let (root, state, manager) = fixture();
    let checks = Cell::new(0);
    assert_eq!(
        state.try_xingshi_formal_health_update(&ipc::fresh_trace().unwrap(), &request(), || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                assert!(matches!(manager.try_lock(), Err(TryLockError::WouldBlock)));
                return true;
            }
            false
        }),
        Err("xingshi.formal_supervisor_stopped")
    );
    assert_eq!(checks.get(), 2);

    checks.set(0);
    assert_eq!(
        state.try_xingshi_formal_health_update(&ipc::fresh_trace().unwrap(), &request(), || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                state
                    .inner
                    .lock()
                    .unwrap()
                    .desired_owner
                    .as_mut()
                    .unwrap()
                    .identity_epoch += 1;
            }
            false
        }),
        Err("beichen.request_owner_mismatch")
    );
    assert_eq!(
        manager.lock().unwrap().snapshot().phase,
        ProcessPhase::Stopped
    );
    drop(manager);
    drop(state);
    std::fs::remove_dir_all(root).unwrap();
}
