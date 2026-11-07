use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn cold_busy_and_foreign_postgres_readiness_never_enter_the_store_observer() {
    let operation = std::sync::Mutex::new(AuthenticatedPostgresOperationState::default());
    let calls = AtomicUsize::new(0);
    let observe = || {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    assert_eq!(
        observe_authenticated_postgres_readiness(&operation, "workspace-a", observe),
        Err("resource.database_index.admission_busy")
    );
    operation
        .lock()
        .unwrap()
        .record_ready("workspace-a".to_owned());
    assert_eq!(
        observe_authenticated_postgres_readiness(&operation, "workspace-b", observe),
        Err("resource.database_index.admission_busy")
    );

    let held = operation.lock().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let reader = threads.spawn(|| {
            sender
                .send(observe_authenticated_postgres_readiness(
                    &operation,
                    "workspace-a",
                    observe,
                ))
                .unwrap();
        });
        let result = receiver.recv_timeout(std::time::Duration::from_secs(2));
        drop(held);
        reader.join().unwrap();
        assert_eq!(
            result.unwrap(),
            Err("resource.database_index.admission_busy")
        );
    });
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn ready_owner_observation_keeps_the_gate_and_preserves_real_errors() {
    let operation = std::sync::Mutex::new(AuthenticatedPostgresOperationState::default());
    operation
        .lock()
        .unwrap()
        .record_ready("workspace-a".to_owned());
    assert_eq!(
        observe_authenticated_postgres_readiness(&operation, "workspace-a", || {
            assert!(matches!(
                operation.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            Ok(7)
        }),
        Ok(7)
    );
    operation
        .lock()
        .unwrap()
        .record_failure("postgres.synthetic_failed");
    assert_eq!(
        observe_authenticated_postgres_readiness(&operation, "workspace-a", || Ok(7)),
        Err("postgres.synthetic_failed")
    );
}
