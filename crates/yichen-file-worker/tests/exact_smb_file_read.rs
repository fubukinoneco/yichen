#![cfg(windows)]

use std::{ffi::OsStr, path::Path};

const APPROVED_ROOT: &str = "Z:/database/codex\u{6d4b}\u{8bd5}\u{7528}";
const APPROVED_ACK: &str = "EXACT_Z_FILE_READ_V1";

fn explicitly_authorized(root: Option<&OsStr>, acknowledgement: Option<&OsStr>) -> bool {
    root == Some(OsStr::new(APPROVED_ROOT)) && acknowledgement == Some(OsStr::new(APPROVED_ACK))
}

fn owned_program_root(path: &Path) -> bool {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    path.is_absolute() && path.starts_with(workspace.join(".validation/r4-20261012"))
        && path.file_name() == Some(OsStr::new("program"))
        && !path.components().any(|part| matches!(part, std::path::Component::ParentDir))
}

#[test]
fn exact_read_guard_requires_fixed_z_ack_and_owned_validation_program_without_io() {
    assert!(explicitly_authorized(Some(OsStr::new(APPROVED_ROOT)), Some(OsStr::new(APPROVED_ACK))));
    assert!(!explicitly_authorized(Some(OsStr::new("Z:/database")), Some(OsStr::new(APPROVED_ACK))));
    assert!(!explicitly_authorized(Some(OsStr::new(APPROVED_ROOT)), None));
    assert!(!explicitly_authorized(None, Some(OsStr::new(APPROVED_ACK))));
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    assert!(owned_program_root(&workspace.join(".validation/r4-20261012/network-file-read-a01/program")));
    assert!(!owned_program_root(Path::new("Z:/outside/program")));
    assert!(!owned_program_root(Path::new("relative/program")));
    assert!(!owned_program_root(&workspace.join("build/yichen-r4-20261011-a01")));
    assert!(!owned_program_root(&workspace.join(".validation/r4-20261012/../../other/program")));
}

#[cfg(feature = "read-diagnostics")]
mod actual {
    use super::*;
    use std::{fs::OpenOptions, io::Write, path::PathBuf, sync::Arc, time::{Duration, Instant}};
    use yichen_file_native::{ConnectedRoot, LogicalDrive, NativeDirectory, NativeDomainOwnerLease,
        NativeError, WindowsIdentityScheme, observe_native_reads, resolve_logical_drive};
    use yichen_file_worker::{FileWorkerConfig, NativeWorker, NativeWorkerLifecycle};

    struct OwnedWorker {
        worker: Arc<NativeWorker>,
        lifecycle: NativeWorkerLifecycle,
        stopped: bool,
    }
    impl OwnedWorker {
        fn launch(config: FileWorkerConfig) -> Self {
            let lease = Arc::new(NativeDomainOwnerLease::acquire(&random_hex(32)).expect("owned kernel lease"));
            let mut lifecycle = None;
            let launched = NativeWorker::launch_observed(config, lease, |created| {
                lifecycle = Some(created);
                Ok(())
            });
            let lifecycle = lifecycle.expect("lifecycle registered before child creation");
            let worker = match launched {
                Ok(worker) => worker,
                Err(error) => {
                    lifecycle.request_stop();
                    let terminal = lifecycle.wait_stopped_until(Instant::now() + Duration::from_secs(10));
                    panic!("normal worker launch failed: {error:?}; terminal={terminal}");
                }
            };
            Self { worker, lifecycle, stopped: false }
        }
        fn stop(&mut self) -> bool {
            self.lifecycle.request_stop();
            self.stopped = self.lifecycle.wait_stopped_until(Instant::now() + Duration::from_secs(10))
                && self.lifecycle.actual_exit();
            self.stopped
        }
    }
    impl Drop for OwnedWorker {
        fn drop(&mut self) {
            if !self.stopped {
                let terminal = self.stop();
                eprintln!("EXACT_FILE_READ cleanup actual_child_exit={terminal}");
            }
        }
    }

    fn random_hex(length: usize) -> String {
        let mut bytes = vec![0; length];
        getrandom::fill(&mut bytes).expect("fresh owned entropy");
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub(super) fn run() {
        const BODY: &[u8] = b"owned-network-file-read\n";
        let program = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_PROGRAM_ROOT")
            .expect("fresh normal worker program root"));
        assert!(owned_program_root(&program), "worker must be in this workspace's owned validation root");
        let program = program.canonicalize().expect("existing owned program");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let validation = workspace.join(".validation/r4-20261012").canonicalize().expect("owned validation root");
        assert!(program.starts_with(validation) && program.file_name() == Some(OsStr::new("program")),
            "resolved program must remain in owned validation");
        let config = FileWorkerConfig::production_from_program_root(&program).expect("normal production layout");
        let mapped = resolve_logical_drive(LogicalDrive::new(b'Z').unwrap()).expect("existing normal Z mapping");
        assert!(mapped.network);
        let approved = ConnectedRoot { path: PathBuf::from(APPROVED_ROOT), source: mapped.source.clone(),
            label: String::new(), network: true };
        let _approved_parent = NativeDirectory::open_connected_with_scheme(
            &approved, Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("approved held parent preflight");
        let name = format!("r4-file-read-{}", random_hex(16));
        let fixture = PathBuf::from(APPROVED_ROOT).join(&name);
        std::fs::create_dir(&fixture).expect("exclusive owned SMB child");
        let mut created = OpenOptions::new().create_new(true).write(true).open(fixture.join("source.bin"))
            .expect("exclusive synthetic SMB file");
        created.write_all(BODY).expect("owned synthetic bytes");
        created.sync_all().expect("owned fixture sync");
        drop(created);
        let source = ConnectedRoot { path: fixture, source: mapped.source.clone(), label: String::new(), network: true };
        let native_parent = NativeDirectory::open_connected_with_scheme(
            &source, Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("strict provider-bound parent");
        let mut native = native_parent.open_file(OsStr::new("source.bin"), false).expect("normal readonly native file");
        let snapshot = native.snapshot().expect("retained provider snapshot");
        assert_eq!(snapshot.identity.scheme(), WindowsIdentityScheme::WindowsFileIndex64);
        assert!(!snapshot.directory);
        assert!(snapshot.creation_time > 0);
        assert_eq!(snapshot.length, BODY.len() as u64);
        let (bytes, reads) = observe_native_reads(|| {
            let mut bytes = native.read_range(snapshot, 0, 4).expect("native preview range");
            bytes.extend(native.read_range(snapshot, 4, BODY.len() as u32 - 4).expect("native remaining download range"));
            bytes
        });
        assert_eq!(bytes, BODY);
        assert_eq!(reads.data_read_requests, 2);
        assert_eq!(reads.native_open_requests, 0, "reads retain the actual file and parent chain");
        assert_eq!(reads.enumeration_api_requests, 0);
        let changed = yichen_file_native::ObjectSnapshot { change_time: snapshot.change_time.wrapping_add(1), ..snapshot };
        let (version, refused) = observe_native_reads(|| native.read_range(changed, 0, 4));
        assert_eq!(version, Err(NativeError::VersionConflict));
        assert_eq!(refused.data_read_requests, 0);
        let (bounds, refused) = observe_native_reads(|| native.read_range(snapshot, u64::MAX, 1));
        assert_eq!(bounds, Err(NativeError::LimitExceeded));
        assert_eq!(refused.snapshot_calls, 0);
        assert_eq!(refused.data_read_requests, 0);
        assert_eq!(native.read_range(snapshot, 0, 1_048_577), Err(NativeError::LimitExceeded));
        assert_eq!(native.write_range(0, b"X"), Err(NativeError::AccessDenied));
        assert_eq!(native.write_range(0, &[]), Err(NativeError::AccessDenied));
        assert_eq!(native.sync(), Err(NativeError::AccessDenied));
        assert_eq!(native.rename_to(&native_parent, "not-renamed.bin"), Err(NativeError::Unavailable));
        assert_eq!(native.snapshot().unwrap(), snapshot, "refused effects do not change the listed version");

        let local = program.parent().unwrap().join(format!("native-read-control-{}", random_hex(16)));
        std::fs::create_dir(&local).expect("exclusive owned local control");
        let local_parent = NativeDirectory::open_trusted(&local).expect("local strict control parent");
        let mut local_writer = local_parent.create_file("local.bin").expect("local writer classification");
        local_writer.write_range(0, BODY).expect("local create writer is not marked readonly");
        local_writer.sync().expect("local writer sync unchanged");
        drop(local_writer);
        let mut local_read = local_parent.open_file(OsStr::new("local.bin"), false).unwrap();
        let local_snapshot = local_read.snapshot().unwrap();
        assert_eq!(local_read.read_range(local_snapshot, 0, BODY.len() as u32).unwrap(), BODY);
        assert_eq!(local_read.write_range(0, b"X"), Err(NativeError::AccessDenied));
        assert_eq!(local_read.sync(), Err(NativeError::AccessDenied));
        drop(local_read);
        let local_movable = local_parent.open_file(OsStr::new("local.bin"), true).expect("legacy movable open");
        assert_eq!(local_movable.snapshot().unwrap(), local_snapshot);
        drop(local_movable);

        let mut owned = OwnedWorker::launch(config);
        let mapped_worker = owned.worker.resolve_drive(LogicalDrive::new(b'Z').unwrap(), None).expect("worker normal Z mapping");
        assert!(mapped_worker.network);
        assert_eq!(mapped_worker.source, mapped.source);
        let parent = owned.worker.open_connected(&source, Some(WindowsIdentityScheme::WindowsFileIndex64), None)
            .expect("normal worker fixed ID64 parent");
        let mut file = parent.open_file(OsStr::new("source.bin"), false).expect("normal worker readonly file");
        let worker_snapshot = file.snapshot().expect("worker retained provider snapshot");
        assert_eq!(worker_snapshot, snapshot);
        let mut bytes = file.read_range(worker_snapshot, 0, 4).expect("worker preview bytes");
        bytes.extend(file.read_range(worker_snapshot, 4, BODY.len() as u32 - 4).expect("worker remaining download bytes"));
        assert_eq!(bytes, BODY);
        assert_eq!(file.read_range(changed, 0, 4), Err(NativeError::VersionConflict));
        assert_eq!(file.read_range(worker_snapshot, u64::MAX, 1), Err(NativeError::LimitExceeded));
        assert_eq!(file.read_range(worker_snapshot, 0, 1_048_577), Err(NativeError::LimitExceeded));
        assert_eq!(file.write_range(0, b"X"), Err(NativeError::AccessDenied));
        assert_eq!(file.sync(), Err(NativeError::AccessDenied));
        assert_eq!(file.snapshot().unwrap(), worker_snapshot);
        let local_source = ConnectedRoot { path: local.clone(), source: local.as_os_str().to_owned(),
            label: String::new(), network: false };
        let local_worker = owned.worker.open_connected(&local_source, Some(WindowsIdentityScheme::WindowsFileId128), None).unwrap();
        let mut writer = local_worker.create_file("worker-local.bin").unwrap();
        writer.write_range(0, BODY).expect("normal worker local writer unchanged");
        writer.sync().unwrap();
        drop(writer);
        let mut reader = local_worker.open_file(OsStr::new("worker-local.bin"), false).unwrap();
        let local_snapshot = reader.snapshot().unwrap();
        assert_eq!(reader.read_range(local_snapshot, 0, BODY.len() as u32).unwrap(), BODY);
        assert_eq!(reader.write_range(0, b"X"), Err(NativeError::AccessDenied));
        assert_eq!(reader.sync(), Err(NativeError::AccessDenied));
        drop(reader);
        drop(local_worker);
        drop(file);
        drop(parent);
        assert!(owned.stop(), "normal worker actual terminal required");
        println!("YICHEN_EXACT_SMB_FILE_READ_V1 fixture={name} native_bytes={} worker_bytes={} native_read_opens={} native_read_enumerations={} pre_read_version_refused=true bounds_refused=true readonly_write_sync_refused=true local_writers_preserved=true actual_child_exit=true selected_source_opened=false domain_a1_gui_qualified=false",
            BODY.len(), BODY.len(), reads.native_open_requests, reads.enumeration_api_requests);
    }
}

#[test]
#[ignore = "requires fixed approved Z root/ack and a fresh normal worker; only owned synthetic files"]
fn exact_authorized_z_native_and_normal_worker_read_ports_preserve_provider_and_readonly_scope() {
    assert!(explicitly_authorized(std::env::var_os("YICHEN_SMB_FILE_READ_ROOT").as_deref(),
        std::env::var_os("YICHEN_SMB_FILE_READ_ACK").as_deref()), "exact approved read probe guard; no IO attempted");
    #[cfg(feature = "read-diagnostics")]
    actual::run();
    #[cfg(not(feature = "read-diagnostics"))]
    panic!("read-diagnostics required; no IO attempted");
}
