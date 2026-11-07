use super::*;

impl RemoteDirectory {
    pub fn available_to_caller_space(&self) -> Result<yichen_file_native::WindowsAvailableSpace, NativeError> {
        self.require_strict()?;
        let reply = self.call(Command::AvailableSpace { cap: self.held.cap.clone() })?;
        match &reply.frame.header {
            Header::Reply { result: Ok(Value::AvailableSpace { observation }), .. } =>
                observation.clone().try_native(self.held.scheme),
            _ => Err(NativeError::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{FileWorkerConfig, NativeWorkerLifecycle};
    use std::{path::PathBuf, time::{Duration, Instant}};
    use yichen_file_native::{LogicalDrive, NativeDomainOwnerLease, WindowsCapacityNamespace};

    struct Stop(NativeWorkerLifecycle);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.request_stop();
            assert!(self.0.wait_stopped_until(Instant::now() + Duration::from_secs(30)),
                "capacity fixture retains ownership until actual worker exit");
        }
    }

    #[test]
    fn capacity_command_reuses_the_original_cap_scope_without_effect_or_allocation() {
        let cap = Cap { generation: "1".repeat(64), source: "2".repeat(64), root: "3".repeat(64),
            id: 1, kind: Kind::Directory };
        let command = Command::AvailableSpace { cap: cap.clone() };
        assert_eq!(command.primary().unwrap().id, cap.id);
        assert_eq!(command.scope(), cap.root);
        assert!(!command.effect());
        assert!(!command.allocates());
        assert!(command.secondary().is_none());
        assert!(command.tertiary().is_none());
    }

    #[test]
    #[ignore = "requires explicitly staged matching normal worker and owned local filesystem"]
    fn owned_worker_capacity_read_is_cap_bound_non_effectful_and_does_not_upgrade_a_browse_cap() {
        let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit normal worker"));
        assert!(executable.is_absolute());
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let mut random = [0u8; 32]; getrandom::fill(&mut random).unwrap();
        let nonce = random.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let path = workspace.join(".validation").join(format!("file-worker-capacity-{nonce}"));
        std::fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        assert!(path.starts_with(workspace.join(".validation")));
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&nonce).unwrap());
        let mut stop = None;
        let worker = NativeWorker::launch_observed(FileWorkerConfig::production(executable), lease, |lifecycle| {
            stop = Some(Stop(lifecycle)); Ok(())
        }).unwrap();
        worker.wait_running(Duration::from_secs(5)).unwrap();
        let mut connected = worker.resolve_drive(LogicalDrive::from_path(&path).unwrap(), None).unwrap();
        assert!(!connected.network, "this fixture does not treat a mapped network source as a local volume");
        connected.path = path;
        let root = worker.open_connected(&connected, None, None).unwrap();
        let first = root.create_directory("capacity-first").unwrap();
        let second = root.create_directory("capacity-second").unwrap();
        let a = first.available_to_caller_space().unwrap();
        let b = second.available_to_caller_space().unwrap();
        assert_eq!(a.directory.identity, first.snapshot().unwrap().identity);
        assert_eq!(a.namespace, b.namespace);
        assert_eq!(a.volume_serial, b.volume_serial);
        assert!(matches!(a.namespace, WindowsCapacityNamespace::LocalVolume { .. }));
        let view = worker.open_view();
        let browse = worker.open_connected(&connected, None, Some(&view)).unwrap();
        assert_eq!(browse.available_to_caller_space(), Err(NativeError::AccessDenied));
        assert!(matches!(worker.call(Command::AvailableSpace { cap: browse.held.cap.clone() }, Vec::new(), None),
            Err(NativeError::AccessDenied)), "stripping the view cannot upgrade the original cap purpose");
        let counts_before = worker.lifecycle().snapshot();
        assert_eq!(first.list_page(0, 2).unwrap().0.len(), 0);
        eprintln!("capacity worker query available={} lifecycle={counts_before:?}", a.available_to_caller);
        drop((browse, first, second, root, worker));
        drop(stop);
    }
}
