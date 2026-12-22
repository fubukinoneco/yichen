use super::super::{
    LISTENER_LISTENING, LISTENER_STOPPING, ListenerAdmission, ServerListenerSnapshot,
    create_listener_thread, spawn_listener_with_transfer,
};
use super::*;
use std::sync::atomic::AtomicUsize;

#[test]
fn accepted_request_errors_and_panics_release_activity_without_reopening_admission() {
    let runtime = DesktopInterconnectState::default();
    let fail = || -> Result<(), &'static str> {
        let _request = runtime.register_owned_source_work()?;
        Err("synthetic.request_failed")
    };
    assert_eq!(fail(), Err("synthetic.request_failed"));
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _request = runtime.register_owned_source_work().unwrap();
            panic!("synthetic accepted request panic");
        }))
        .is_err()
    );
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0);
    let accepted = runtime.register_owned_source_work().unwrap();
    control_pool_adapter::stop_reaper(&runtime);
    assert_eq!(
        runtime.register_owned_source_work().err(),
        Some("interconnect.runtime_stopped")
    );
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 1);
    drop(accepted);
    runtime.shutdown().unwrap();
    assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0);
    assert_eq!(
        runtime.register_owned_source_work().err(),
        Some("interconnect.runtime_stopped")
    );
}

#[test]
fn terminal_freeze_rejects_new_tls_but_ordinary_listener_stop_remains_a_source_fence() {
    let runtime = DesktopInterconnectState::default();
    let accepted = runtime.register_owned_source_work().unwrap();
    let (listener, client) = super::super::tests::shutdown_test_listener();
    let address = listener.local_addr().unwrap();
    let entered = Arc::new(AtomicUsize::new(0));
    let observed = entered.clone();
    let mut handle = spawn_listener_with_transfer(
        listener,
        Arc::new(ListenerAdmission::new(2)),
        "personal_host",
        None,
        Some(runtime.keepalive_stopped.clone()),
        None,
        move |_, _| {
            observed.fetch_add(1, Ordering::AcqRel);
        },
        create_listener_thread,
    )
    .unwrap();
    control_pool_adapter::stop_reaper(&runtime);
    assert_eq!(
        handle.state(),
        LISTENER_LISTENING,
        "freezing new admission is not a fake listener stop"
    );
    assert!(
        client
            .connect_candidates(&[format!("https://{address}")])
            .is_err()
    );
    assert_eq!(
        entered.load(Ordering::Acquire),
        0,
        "terminal factory rejects before business dispatch"
    );
    let worker = handle.begin_stop().unwrap();
    assert_eq!(
        handle.state(),
        LISTENER_STOPPING,
        "ordinary StopServer/reconfigure still uses immediate signal_stop"
    );
    let snapshot = ServerListenerSnapshot {
        enabled: true,
        state: handle.state(),
        restore_in_progress: false,
        listen_addresses: vec![],
        tls_fingerprint: None,
        error_code: None,
        admission: runtime.server_listener_admission_snapshot(),
    };
    assert!(
        !snapshot.is_available(),
        "a source cannot borrow terminal grace after a real listener stop"
    );
    worker.join().unwrap();
    assert_eq!(
        *runtime.owned_source_activity.0.lock().unwrap(),
        1,
        "normal listener stop does not reclassify the owned work as completed"
    );
    drop(accepted);
    runtime.shutdown().unwrap();
}
