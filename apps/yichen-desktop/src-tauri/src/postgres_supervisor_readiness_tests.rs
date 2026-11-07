use super::*;

#[test]
fn passive_postgres_observation_yields_to_manager_without_activation_or_health_probes() {
    let root = std::env::temp_dir().join(format!(
        "yichen-postgres-supervisor-{}",
        ipc::random_hex(16).unwrap()
    ));
    std::fs::create_dir(&root).unwrap();
    let layout =
        DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&root.join("Data")))
            .unwrap();
    let state = DesktopPostgresState::new(layout);
    let activation = state.workspace_activation.lock().unwrap();
    let manager = state.manager.lock().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let reader = threads.spawn(|| {
            sender.send(state.runtime_readiness_observation()).unwrap();
        });
        let result = receiver.recv_timeout(std::time::Duration::from_secs(2));
        drop(manager);
        drop(activation);
        reader.join().unwrap();
        assert_eq!(result.unwrap(), Err("postgres.runtime_observation_busy"));
    });
    assert_eq!(state.runtime_readiness_observation(), Ok(false));
    assert!(state.manager.lock().unwrap().is_none());
    assert!(state.active_workspace_key.lock().unwrap().is_none());
    assert!(state.resources.lock().unwrap().is_none());
    drop(state);
    std::fs::remove_dir_all(root).unwrap();
}
