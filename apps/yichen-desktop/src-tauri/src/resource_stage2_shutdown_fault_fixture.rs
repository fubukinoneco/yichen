use super::ResourceStage2DirectRuntime;

pub(crate) fn poison_shutdown_gate(runtime: &ResourceStage2DirectRuntime) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _active = runtime
            .active_operations
            .0
            .lock()
            .expect("clean fixture gate");
        panic!("expected R14 Stage2 shutdown gate fault");
    }));
    assert!(
        result.is_err(),
        "the fixture must poison the real runtime gate"
    );
    assert!(runtime.active_operations.0.is_poisoned());
}

pub(crate) fn restore_shutdown_gate(runtime: &ResourceStage2DirectRuntime) {
    assert!(runtime.active_operations.0.is_poisoned());
    runtime.active_operations.0.clear_poison();
}
