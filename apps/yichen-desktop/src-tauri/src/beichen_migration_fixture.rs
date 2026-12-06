use super::*;

pub(super) fn report_admission_failure(
    error: &yichen_managed_sidecar::ManagedSidecarError,
    readiness: BeichenReadiness,
) {
    let code = error.failure_code().filter(|code| {
        !code.is_empty()
            && code.len() <= 128
            && code.contains('.')
            && code.split('.').all(|segment| {
                !segment.is_empty()
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
    });
    eprintln!(
        "I3 fixture stage=migration_task_admission kind={:?} failure_code={} readiness={readiness:?}",
        error.kind(),
        code.unwrap_or("<unavailable>"),
    );
}

impl DesktopBeichenState {
    pub(crate) fn new_with_migration_fixture_runtime(layout: DataRootLayout, runtime: PathBuf) -> Self {
        Self::with_runtime_override(layout, Some(runtime))
    }

    pub(crate) fn migration_fixture_probe(&self, person_id: &str, action: &str) -> Value {
        assert!(matches!(action, "read" | "source_append" | "target_append" | "forget_preparation"));
        self.bounded_sidecar_operation(person_id, "fixture.migration.probe", json!({"action":action}),
            &ipc::fresh_trace().unwrap()).unwrap()
    }

    pub(crate) fn migration_fixture_pump(&self, person_id: &str) -> Result<bool, &'static str> {
        let request_id = format!(
            "beichen-migration-fixture-pump-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let cancellation = match self.try_begin_private_operation(&request_id, person_id, false) {
            Ok(cancellation) => cancellation,
            Err("beichen.operation_busy") => return Ok(false),
            Err(code) => return Err(code),
        };
        let result = (|| {
            let lease = self.operation_lease(&request_id, &cancellation)?;
            self.operation_owner_is_current(&lease)?;
            let mut manager = match lease.manager.try_lock() {
                Ok(manager) => manager,
                Err(TryLockError::WouldBlock) => return Ok(false),
                Err(TryLockError::Poisoned(_)) => return Err("beichen.state_unavailable"),
            };
            let pid = manager.snapshot().operating_system_pid;
            if pid.is_none() || manager.readiness() != BeichenReadiness::RuntimeReady {
                return Err("beichen.not_running");
            }
            // The fixture has no main.setup maintenance thread. Use its exact drain,
            // not a synchronous qualification shortcut or a faster reply loop.
            manager.drain_background_host_requests().map_err(|_| "beichen.host_drain_failed")?;
            let current_pid = manager.snapshot().operating_system_pid;
            drop(manager);
            self.operation_owner_is_current(&lease)?;
            if current_pid != pid {
                return Err("beichen.request_owner_mismatch");
            }
            Ok(true)
        })();
        self.finish_operation(&request_id, &cancellation);
        result
    }
}
