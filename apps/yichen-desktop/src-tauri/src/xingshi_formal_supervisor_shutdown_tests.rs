use super::*;

fn fixture() -> (PathBuf, DesktopXingshiFormalState) {
    let root = std::env::temp_dir().join(format!(
        "yichen-formal-pass-{}",
        ipc::random_hex(16).unwrap()
    ));
    fs::create_dir(&root).unwrap();
    let mut state = DesktopXingshiFormalState::new(root.join("artifacts")).unwrap();
    state.notice_outbox = Err("xingshi.notice_not_used_by_supervisor_fixture");
    state.supervisor_generation.store(7, Ordering::Release);
    (root, state)
}

#[test]
fn stopped_and_offline_passes_are_fenced_without_breaking_generation_only_cleanup() {
    let (root, state) = fixture();
    assert_eq!(state.ensure_supervisor_pass_current(7), Ok(()));
    state.supervisor_shutdown.store(true, Ordering::Release);
    assert_eq!(
        state.ensure_supervisor_pass_current(7),
        Err("xingshi.formal_supervisor_stopped")
    );
    assert_eq!(state.ensure_supervisor_generation(7), Ok(()));
    state.supervisor_shutdown.store(false, Ordering::Release);
    state.offline_recovery_active.store(true, Ordering::Release);
    assert_eq!(
        state.ensure_supervisor_pass_current(7),
        Err("xingshi.offline_recovery_active")
    );
    assert_eq!(state.ensure_supervisor_generation(7), Ok(()));
    assert_eq!(
        state.ensure_supervisor_pass_current(6),
        Err("xingshi.formal_supervisor_superseded")
    );
    drop(state);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_a_stale_supervisor_exit_claims_its_worker_stop_obligation() {
    let (root, state) = fixture();
    state.supervisor_shutdown.store(true, Ordering::Release);
    assert!(!state.take_supervisor_exit_active_stop(7));
    state
        .supervisor_stop_active_on_exit
        .store(true, Ordering::Release);
    assert!(!state.take_supervisor_exit_active_stop(6));
    assert!(state.take_supervisor_exit_active_stop(7));
    assert!(!state.take_supervisor_exit_active_stop(7));
    drop(state);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_supervisor_generation_does_not_inherit_an_old_exit_stop_obligation() {
    let (root, state) = fixture();
    state
        .supervisor_stop_active_on_exit
        .store(true, Ordering::Release);
    let app = tauri::test::mock_builder()
        .manage(state)
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let handle = app.handle().clone();
    let state = handle.state::<DesktopXingshiFormalState>();
    let (sender, receiver) = std::sync::mpsc::channel();
    state
        .start_supervisor_with_runner(handle.clone(), move |app, _, generation| {
            let state = app.state::<DesktopXingshiFormalState>();
            sender
                .send((
                    generation,
                    state.supervisor_stop_active_on_exit.load(Ordering::Acquire),
                ))
                .unwrap();
        })
        .unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
        (8, false)
    );
    assert!(state.stop_supervisor_with_timeout(Duration::from_secs(2)));
    drop(handle);
    drop(app);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_stop_between_stages_prevents_the_next_effect_without_a_sleep() {
    let (root, state) = fixture();
    let state = Arc::new(state);
    let effects = AtomicU64::new(0);
    let entered = std::sync::Barrier::new(2);
    let proceed = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        let pass = threads.spawn(|| {
            state.ensure_supervisor_pass_current(7).unwrap();
            entered.wait();
            proceed.wait();
            state.ensure_supervisor_pass_current(7)?;
            effects.fetch_add(1, Ordering::SeqCst);
            Ok::<_, &'static str>(())
        });
        entered.wait();
        state.supervisor_shutdown.store(true, Ordering::Release);
        proceed.wait();
        assert_eq!(
            pass.join().unwrap(),
            Err("xingshi.formal_supervisor_stopped")
        );
    });
    assert_eq!(effects.load(Ordering::SeqCst), 0);
    assert!(formal_supervisor_error_is_deferred(
        "resource.database_index.admission_busy"
    ));
    assert!(!formal_supervisor_error_stops_worker(
        "resource.database_index.admission_busy"
    ));
    drop(state);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stopped_health_report_returns_before_requiring_or_dispatching_to_beichen() {
    let (root, state) = fixture();
    state.supervisor_shutdown.store(true, Ordering::Release);
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    assert_eq!(
        report_formal_health_to_beichen(app.handle(), &state, 1, 7),
        Err("xingshi.formal_supervisor_stopped")
    );
    drop(app);
    drop(state);
    fs::remove_dir_all(root).unwrap();
}
