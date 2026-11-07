#![cfg(all(windows, feature = "worker-proof", feature = "read-diagnostics"))]

#[path = "../src/binary_io.rs"]
mod binary_io;
#[path = "support/native_fixture.rs"]
mod fixture;
#[path = "../src/overwrite_wire.rs"]
mod overwrite_wire;
#[path = "../src/protocol.rs"]
mod protocol;
#[path = "../src/read_diagnostics.rs"]
mod read_diagnostics;
#[path = "../src/wire.rs"]
mod wire;

use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use yichen_file_native::{
    NativeDirectory, NativeDomainOwnerLease, NativeError, observe_native_reads,
};
use yichen_file_worker::{FILE_WORKER_PROTOCOL_VERSION, FileWorkerBuildInfo, FileWorkerConfig, NativeWorker, observe_worker_reads};
use yichen_runtime::ProcessPhase;

fn native_counts(c: &yichen_file_native::NativeReadObservation) -> serde_json::Value {
    serde_json::json!({"opens": c.native_open_requests, "snapshots": c.snapshot_calls,
        "metadata_api_requests": c.metadata_api_requests, "enum_api_requests": c.enumeration_api_requests,
        "enum_buffer_capacity_bytes": c.enumeration_buffer_capacity_bytes,
        "observed_records_including_offset_rescan": c.observed_directory_records,
        "data_read_requests": c.data_read_requests, "enumerated_entity_count": c.enumerated_directories.len()})
}

struct OwnedReadViewWorker {
    worker: Option<Arc<NativeWorker>>,
    lifecycle: yichen_file_worker::NativeWorkerLifecycle,
    monitor: Option<yichen_file_worker::NativeWorkerMonitor>,
    stop_started: bool,
    label: &'static str,
}

impl OwnedReadViewWorker {
    fn launch(executable: &std::path::Path, label: &'static str) -> Self {
        let mut config = FileWorkerConfig::production(executable.to_owned());
        config.restart_policy = yichen_runtime::RestartPolicy::limited(1, 60_000, 50, 100).unwrap();
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&fixture::digest()).unwrap());
        let mut lifecycle = None;
        let started = Instant::now();
        let launched = NativeWorker::launch_observed(config, lease, |observed| {
            lifecycle = Some(observed);
            Ok(())
        });
        let monitor = launched.as_ref().ok().map(|worker| worker.lifecycle_monitor());
        let mut owned = Self {
            worker: launched.as_ref().ok().cloned(),
            lifecycle: lifecycle.expect("owned launch records its lifecycle before child creation"),
            monitor,
            stop_started: false,
            label,
        };
        println!("READ_VIEW startup label={label} elapsed_ms={} snapshot={:?}",
            started.elapsed().as_millis(), owned.lifecycle.snapshot());
        if launched.is_err() {
            let stopped = owned.stop();
            panic!("owned normal6 startup failed; actual terminal={stopped}");
        }
        owned
    }

    fn stop(&mut self) -> bool {
        self.stop_started = true;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(10);
        self.lifecycle.request_stop();
        drop(self.worker.take());
        let exited = self.lifecycle.wait_stopped_until(deadline);
        loop {
            let snapshot = self.lifecycle.snapshot();
            let joined = self.monitor.as_ref().is_none_or(|monitor| monitor.threads_finished());
            let stopped = exited && self.lifecycle.actual_exit()
                && snapshot.host_io_threads == 0 && snapshot.host_supervisor_threads == 0 && joined;
            if stopped || Instant::now() >= deadline {
                println!("READ_VIEW terminal label={} actual_terminal={stopped} elapsed_ms={} snapshot={snapshot:?}",
                    self.label, started.elapsed().as_millis());
                return stopped;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for OwnedReadViewWorker {
    fn drop(&mut self) {
        if !self.stop_started { let _ = self.stop(); }
    }
}

#[test]
#[ignore = "exact owned matching-ABI fixture; two workers and one restart, no PG or user files"]
fn native_worker_owned_read_view_rebinding_and_generation_retirement() {
    assert_eq!(FILE_WORKER_PROTOCOL_VERSION, 13);
    let executable = std::path::PathBuf::from(
        std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("exact prepared matching-ABI executable"));
    assert!(executable.is_absolute() && executable.is_file());
    let fixture = fixture::Fixture::new("read-view-rebind-normal6");
    let root = fixture.directory("primary");
    let foreign_root = fixture.directory("foreign");
    fs::create_dir(root.path.join("entered")).unwrap();
    fs::write(root.path.join("entered/marker.bin"), b"owned read-view marker").unwrap();
    fs::write(foreign_root.path.join("foreign.bin"), b"live foreign positive control").unwrap();
    let mut primary = OwnedReadViewWorker::launch(&executable, "primary");
    let mut foreign = OwnedReadViewWorker::launch(&executable, "foreign");
    let initial_pid = primary.lifecycle.snapshot().process.operating_system_pid.unwrap();
    let foreign_pid = foreign.lifecycle.snapshot().process.operating_system_pid.unwrap();
    {
        let worker = primary.worker.as_ref().unwrap();
        let other_worker = foreign.worker.as_ref().unwrap();
        assert_eq!(worker.snapshot().process.restart_attempts_in_window, 0);
        assert_eq!(other_worker.snapshot().process.restart_attempts_in_window, 0);
        let old_view = worker.open_view();
        let next_view = worker.open_view();
        let foreign_view = other_worker.open_view();
        let old_root = worker.open_connected(&root, None, Some(&old_view)).unwrap();
        let old_child = old_root.open_directory(OsStr::new("entered")).unwrap();
        let other_root = other_worker.open_connected(&foreign_root, None, Some(&foreign_view)).unwrap();
        assert_eq!(other_root.list_page(0, 16).unwrap().0, vec![OsStr::new("foreign.bin").to_owned()]);
        let original = old_root.snapshot().unwrap();
        let ((next_root, next_child), rebind_trace) = observe_worker_reads(|| {
            (old_root.with_read_view(&next_view).unwrap(), old_child.with_read_view(&next_view).unwrap())
        });
        assert_eq!(rebind_trace.ipc_requests, 0, "bridge must not reopen native paths or capabilities");
        assert_eq!(next_root.snapshot().unwrap(), original);
        assert_eq!(next_child.list_page(0, 16).unwrap().0, vec![OsStr::new("marker.bin").to_owned()]);
        assert_eq!(old_root.with_read_view(&foreign_view).err(), Some(NativeError::Unavailable));
        assert_eq!(other_root.with_read_view(&next_view).err(), Some(NativeError::Unavailable));
        let closed_view = worker.open_view();
        closed_view.close();
        assert_eq!(old_root.with_read_view(&closed_view).err(), Some(NativeError::Unavailable));
        let no_view = worker.open_connected(&root, None, None).unwrap();
        assert_eq!(no_view.with_read_view(&next_view).err(), Some(NativeError::Unavailable));
        old_view.close();
        assert_eq!(old_root.snapshot(), Err(NativeError::Unavailable));
        assert_eq!(old_child.list_page(0, 16), Err(NativeError::Unavailable));
        assert_eq!(old_root.with_read_view(&next_view).err(), Some(NativeError::Unavailable));
        assert_eq!(next_child.list_page(0, 16).unwrap().0, vec![OsStr::new("marker.bin").to_owned()]);
        assert_eq!(next_root.list_page(0, 16).unwrap().0, vec![OsStr::new("entered").to_owned()]);

        let previous_generation = worker.snapshot().generation.unwrap();
        worker.request_restart();
        worker.wait_running(Duration::from_secs(10)).expect("the one owned restart reaches its real ready handshake");
        let restarted = worker.snapshot();
        println!("READ_VIEW restarted snapshot={restarted:?}");
        assert_ne!(restarted.generation.as_deref(), Some(previous_generation.as_str()));
        assert!(restarted.process.operating_system_pid.is_some());
        assert_eq!(restarted.process.restart_attempts_in_window, 1);
        assert_eq!(restarted.host_io_threads, 2, "old-generation IO was reaped before new child readiness");
        let current_view = worker.open_view();
        assert_eq!(next_root.with_read_view(&current_view).err(), Some(NativeError::Unavailable));
        assert_eq!(next_child.with_read_view(&current_view).err(), Some(NativeError::Unavailable));
        assert_eq!(next_root.snapshot(), Err(NativeError::Unavailable));
        let current_root = worker.open_connected(&root, None, Some(&current_view)).unwrap();
        assert_eq!(current_root.list_page(0, 16).unwrap().0, vec![OsStr::new("entered").to_owned()]);
        assert_eq!(other_worker.snapshot().process.operating_system_pid, Some(foreign_pid));
        assert_eq!(other_worker.snapshot().process.restart_attempts_in_window, 0);
        assert_eq!(other_root.list_page(0, 16).unwrap().0, vec![OsStr::new("foreign.bin").to_owned()]);
    }
    assert!(foreign.stop(), "foreign owned child and IO tail must actually stop");
    assert!(primary.stop(), "primary owned child and IO tail must actually stop");
    fixture.write_report("read-view-rebinding.json", &serde_json::json!({
        "protocol": FILE_WORKER_PROTOCOL_VERSION, "production_build_required": true,
        "initial_primary_pid": initial_pid, "foreign_pid": foreign_pid,
        "controlled_restarts": 1, "native_rebind_dispatches": 0,
        "scope": "owned synthetic normal6 read views; no A1, Host, PG, SMB or UI acceptance",
    }));
}

#[test]
#[ignore = "only owned synthetic NTFS files and real file-worker child; no Explorer, mappings or SMB"]
fn native_worker_bounded_views_raw_bytes_and_actual_exit() {
    let fixture = fixture::Fixture::new("worker");
    let a = fixture.directory("a");
    let b = fixture.directory("b");
    let c = fixture.directory("c");
    for index in 0..128 {
        fs::write(
            b.path.join(format!("file-{index:04}.bin")),
            [index as u8; 32],
        )
        .unwrap();
    }
    fs::create_dir(b.path.join("unclicked")).unwrap();
    fs::write(
        b.path.join("unclicked").join("private-oracle.bin"),
        b"must not enumerate",
    )
    .unwrap();
    let body: Vec<_> = (0..8 * 1024 * 1024)
        .map(|i| ((i * 31 + i / 17) % 251) as u8)
        .collect();
    fs::write(b.path.join("body.bin"), &body).unwrap();
    let direct =
        NativeDirectory::open_trusted(&b.path).expect("strict owned fixture before spawning");
    let expected = direct.snapshot().unwrap();
    let lease = Arc::new(NativeDomainOwnerLease::acquire(&fixture::digest()).unwrap());
    let mut config = FileWorkerConfig::new(fixture::executable());
    config.read_timeout = Duration::from_secs(2);
    config.restart_policy = yichen_runtime::RestartPolicy::limited(3, 60_000, 50, 100).unwrap();
    let start = Instant::now();
    let worker = NativeWorker::launch(config, lease.clone()).unwrap();
    let startup_us = start.elapsed().as_micros();
    let monitor = worker.lifecycle_monitor();
    let view_a = worker.open_view();
    let view_b = worker.open_view();
    let view_c = worker.open_view();
    let held_a = worker.open_connected(&a, None, Some(&view_a)).unwrap();
    let held_b = worker.open_connected(&b, None, Some(&view_b)).unwrap();
    let held_c = worker.open_connected(&c, None, Some(&view_c)).unwrap();
    assert_eq!(
        held_b.snapshot().unwrap(),
        expected,
        "all native snapshot fields survive IPC"
    );
    assert_eq!(
        held_b.continuity_evidence().unwrap(),
        direct.continuity_evidence().unwrap()
    );

    let (slow_tx, slow_rx) = mpsc::channel();
    let slow = held_a.clone();
    let slow_thread = thread::spawn(move || {
        slow_tx.send(slow.proof_read_delay(1_100)).unwrap();
    });
    fixture::until(Duration::from_secs(1), || {
        worker.snapshot().active_reads == 1
    });
    let (queued_tx, queued_rx) = mpsc::channel();
    let queued = held_c.clone();
    let queued_thread = thread::spawn(move || {
        queued_tx.send(queued.proof_read_delay(250)).unwrap();
    });
    fixture::until(Duration::from_secs(1), || {
        worker.snapshot().queued_reads == 1
    });
    let healthy_start = Instant::now();
    let (names, _) = held_b.list_page(0, 128).unwrap();
    let metadata = held_b.metadata_batch(&names).unwrap();
    assert_eq!(metadata.len(), 128);
    assert!(metadata.iter().all(Result::is_ok));
    let healthy_us = healthy_start.elapsed().as_micros();
    assert!(
        healthy_start.elapsed() < Duration::from_millis(500),
        "healthy root must not wait for A"
    );
    let close_start = Instant::now();
    view_c.close();
    view_a.close();
    assert!(close_start.elapsed() < Duration::from_millis(100));
    assert_eq!(
        queued_rx.recv_timeout(Duration::from_millis(200)).unwrap(),
        Err(NativeError::Unavailable)
    );
    assert_eq!(
        slow_rx.recv_timeout(Duration::from_millis(200)).unwrap(),
        Err(NativeError::Unavailable)
    );
    queued_thread.join().unwrap();
    slow_thread.join().unwrap();
    assert_eq!(worker.snapshot().process.phase, ProcessPhase::Running);
    assert_eq!(
        worker.snapshot().active_reads,
        1,
        "close does not refund the still-live OS slot"
    );
    let replacement_view = worker.open_view();
    let replacement = worker
        .open_connected(&a, None, Some(&replacement_view))
        .unwrap();
    assert!(
        replacement.list_page(0, 128).unwrap().0.is_empty(),
        "new view survives the old cancelled completion"
    );
    fixture::until(Duration::from_secs(2), || {
        worker.snapshot().active_reads == 0 && worker.snapshot().queued_reads == 0
    });

    let fast_a = worker.open_connected(&a, None, None).unwrap();
    let fast_b = worker.open_connected(&b, None, None).unwrap();
    let fa = fast_a.clone();
    let fb = fast_b.clone();
    let ta = thread::spawn(move || fa.proof_fast_read_delay(1_000));
    let tb = thread::spawn(move || fb.proof_fast_read_delay(1_000));
    fixture::until(Duration::from_secs(1), || {
        worker.snapshot().active_reads == 2
    });
    let mut waiters = Vec::new();
    for _ in 0..10 {
        let same_root = fast_a.clone();
        waiters.push(thread::spawn(move || same_root.list_page(0, 128)));
    }
    let start = Instant::now();
    let status = worker.snapshot();
    status.process.validate().unwrap();
    assert!(start.elapsed() < Duration::from_millis(100));
    ta.join().unwrap().unwrap();
    tb.join().unwrap().unwrap();
    let limited = waiters
        .into_iter()
        .map(|t| t.join().unwrap())
        .filter(|r| matches!(r, Err(NativeError::LimitExceeded)))
        .count();
    assert!(
        limited > 0,
        "bounded queue rejects overflow rather than spawning more IO"
    );
    fixture::until(Duration::from_secs(2), || {
        worker.snapshot().active_reads == 0 && worker.snapshot().queued_reads == 0
    });

    let mut samples = Vec::new();
    for repeat in 0..=20 {
        let start = Instant::now();
        let ((native_names, native_more, native_metadata), native_trace) =
            observe_native_reads(|| {
                let (n, more) = direct.list_page(0, 128).unwrap();
                let m = direct.metadata_batch(&n).unwrap();
                (n, more, m)
            });
        let native_us = start.elapsed().as_micros();
        let start = Instant::now();
        let ((remote_names, remote_more, remote_metadata), remote_trace) =
            observe_worker_reads(|| {
                let (n, more) = held_b.list_page(0, 128).unwrap();
                let m = held_b.metadata_batch(&n).unwrap();
                (n, more, m)
            });
        let remote_us = start.elapsed().as_micros();
        assert_eq!(
            (remote_names, remote_more, remote_metadata),
            (native_names, native_more, native_metadata)
        );
        assert_eq!(
            native_counts(&remote_trace.native),
            native_counts(&native_trace),
            "same field/proof and current-layer native calls"
        );
        assert_eq!(
            remote_trace.native.enumerated_directories,
            vec![expected.identity]
        );
        assert_eq!(remote_trace.native.data_read_requests, 0);
        assert_eq!(
            remote_trace.ipc_requests, 2,
            "one layer list plus one bounded metadata batch"
        );
        samples.push(
            serde_json::json!({"repeat":repeat,"state":if repeat==0 {"setup-warm"} else {"warm"},
            "native_us":native_us,"worker_us":remote_us,"worker_native_us":remote_trace.native_us,
            "worker_ipc_requests":remote_trace.ipc_requests,"native":native_counts(&native_trace)}),
        );
    }

    fixture.write_report("list-samples.json", &serde_json::json!({"startup_us":startup_us,"healthy_root_during_slow_read_us":healthy_us,"samples":samples}));
    fs::write(b.path.join("single-link.bin"), b"hardlink safety").unwrap();
    fs::hard_link(
        b.path.join("single-link.bin"),
        b.path.join("second-link.bin"),
    )
    .unwrap();
    assert!(matches!(
        held_b.metadata(OsStr::new("single-link.bin")),
        Err(NativeError::UnsafeObject)
    ));
    let junction = b.path.join("junction");
    fixture::junction(&junction, &b.path.join("unclicked"));
    assert!(matches!(
        held_b.open_directory(OsStr::new("junction")),
        Err(NativeError::UnsafeObject)
    ));
    assert!(matches!(
        held_b.metadata(OsStr::new("junction")),
        Err(NativeError::UnsafeObject)
    ));
    assert!(held_b.open_directory(OsStr::new("..")).is_err());
    use std::os::windows::ffi::OsStringExt;
    let raw_name = std::ffi::OsString::from_wide(&[
        0xd800,
        b'-' as u16,
        b'r' as u16,
        b'a' as u16,
        b'w' as u16,
    ]);
    fs::write(b.path.join(&raw_name), b"raw UTF16 only").unwrap();
    assert!(held_b.list_page(0, 256).unwrap().0.contains(&raw_name));
    assert_eq!(
        held_b.metadata(&raw_name).unwrap(),
        direct.metadata(&raw_name).unwrap()
    );
    assert_eq!(
        worker
            .open_connected(
                &b,
                Some(yichen_file_native::WindowsIdentityScheme::WindowsFileIndex64),
                None
            )
            .err(),
        NativeDirectory::open_connected_with_scheme(
            &b,
            Some(yichen_file_native::WindowsIdentityScheme::WindowsFileIndex64)
        )
        .err()
    );

    // Proof fields cover changed entities, not only equal copies on a happy path.
    let mut changed = held_b.create_file("changed.bin").unwrap();
    changed.write_range(0,b"before").unwrap();
    let old = changed.snapshot().unwrap();
    changed.write_range(0,b"after-longer").unwrap();
    assert!(matches!(
        changed.read_range(old, 0, 6),
        Err(NativeError::VersionConflict)
    ));

    let mut direct_file = direct.open_file(OsStr::new("body.bin"), false).unwrap();
    let mut remote_file = held_b.open_file(OsStr::new("body.bin"), false).unwrap();
    let body_snapshot = direct_file.snapshot().unwrap();
    assert_eq!(remote_file.snapshot().unwrap(), body_snapshot);
    let mut byte_samples = Vec::new();
    for repeat in 0..=5 {
        let start = Instant::now();
        let mut native_hash = Sha256::new();
        for chunk in 0..8 {
            native_hash.update(
                direct_file
                    .read_range(body_snapshot, chunk * 1_048_576, 1_048_576)
                    .unwrap(),
            );
        }
        let native_us = start.elapsed().as_micros();
        let start = Instant::now();
        let mut remote_hash = Sha256::new();
        for chunk in 0..8 {
            remote_hash.update(
                remote_file
                    .read_range(body_snapshot, chunk * 1_048_576, 1_048_576)
                    .unwrap(),
            );
        }
        let worker_us = start.elapsed().as_micros();
        assert_eq!(remote_hash.finalize(), native_hash.finalize());
        byte_samples.push(serde_json::json!({"repeat":repeat,"raw_bytes":body.len(),"native_read_us":native_us,"worker_read_us":worker_us}));
    }
    let raw_root = worker.open_connected(&b, None, None).unwrap();
    let remote_private = raw_root.create_private_directory("private-worker").unwrap();
    let native_private = direct.create_private_directory("private-native").unwrap();
    let mut write_samples = Vec::new();
    for repeat in 0..=5 {
        let mut native_staging = native_private
            .create_staging(&format!("chunk-{repeat}"))
            .unwrap();
        let mut worker_staging = remote_private
            .create_staging(&format!("chunk-{repeat}"))
            .unwrap();
        let start = Instant::now();
        for (index, bytes) in body.chunks(1_048_576).enumerate() {
            native_staging
                .write_range(index as u64 * 1_048_576, bytes)
                .unwrap();
        }
        let native_us = start.elapsed().as_micros();
        let start = Instant::now();
        for (index, bytes) in body.chunks(1_048_576).enumerate() {
            worker_staging
                .write_range(index as u64 * 1_048_576, bytes)
                .unwrap();
        }
        let worker_us = start.elapsed().as_micros();
        assert_eq!(worker_staging.snapshot().unwrap().length, body.len() as u64);
        assert!(matches!(
            worker_staging.write_range(0, &vec![0; 1_048_577]),
            Err(NativeError::LimitExceeded)
        ));
        assert_eq!(
            worker_staging
                .read_range(worker_staging.snapshot().unwrap(), 0, 1_048_576)
                .unwrap(),
            body[..1_048_576]
        );
        write_samples.push(serde_json::json!({"repeat":repeat,"raw_bytes":body.len(),"sync_per_chunk":true,"native_write_us":native_us,"worker_write_us":worker_us}));
    }
    for _ in 0..300 {
        drop(held_b.open_file(OsStr::new("body.bin"), false).unwrap());
    }
    fixture::until(Duration::from_secs(3), || {
        worker.snapshot().retained_objects < 32
    });
    assert!(
        remote_file.snapshot().is_ok(),
        "live held file is not evicted for cap quota"
    );
    drop(changed);
    drop(remote_file);
    drop(raw_root);
    drop(remote_private);

    let old_generation = worker.snapshot().generation.unwrap();
    let start = Instant::now();
    assert_eq!(
        fast_a.proof_create_then_exit("effect-before-exit.bin"),
        Err(NativeError::EffectUncertain)
    );
    let effect_exit_us = start.elapsed().as_micros();
    assert!(a.path.join("effect-before-exit.bin").is_file());
    worker.wait_running(Duration::from_secs(5)).unwrap();
    assert_ne!(
        worker.snapshot().generation.as_deref(),
        Some(old_generation.as_str())
    );
    assert_eq!(fast_a.snapshot(), Err(NativeError::Unavailable));
    fixture::until(Duration::from_secs(2), || {
        worker.snapshot().host_io_threads == 2
    });
    let mut restarts = Vec::new();
    for attempt in 2..=3 {
        let generation = worker.snapshot().generation;
        let start = Instant::now();
        worker.request_restart();
        fixture::until(Duration::from_secs(5), || {
            worker.snapshot().process.phase == ProcessPhase::Running
                && worker.snapshot().generation != generation
        });
        restarts.push(start.elapsed().as_micros());
        assert_eq!(
            worker.snapshot().process.restart_attempts_in_window,
            attempt
        );
        assert_eq!(
            worker.snapshot().host_io_threads,
            2,
            "old pipe threads reaped before next child"
        );
    }
    worker.request_restart();
    fixture::until(Duration::from_secs(5), || {
        worker.snapshot().process.phase == ProcessPhase::RestartExhausted
    });
    assert_eq!(worker.snapshot().process.operating_system_pid, None);
    worker.snapshot().process.validate().unwrap();
    drop(held_a);
    drop(held_b);
    drop(held_c);
    drop(replacement);
    drop(fast_a);
    drop(fast_b);
    drop(worker);
    fixture::until(Duration::from_secs(3), || monitor.threads_finished());
    assert_eq!(monitor.snapshot().host_io_threads, 0);
    assert_eq!(monitor.snapshot().host_supervisor_threads, 0);
    let digest = lease.binding_digest().to_owned();
    drop(lease);
    drop(
        NativeDomainOwnerLease::acquire(&digest)
            .expect("no surviving child lease after actual exit"),
    );
    fixture.write_report("worker-results.json", &serde_json::json!({"schema":"f3.native-worker-b.v1",
        "startup_us":startup_us,"healthy_root_during_slow_read_us":healthy_us,"effect_exit_us":effect_exit_us,
        "restart_us":restarts,"bounded_queue_refusals":limited,"host_threads_after_last_client":0,
        "list_samples":samples,"raw_read_samples":byte_samples,"durable_raw_write_samples":write_samples,
        "scope":"actual production executor/proxy; synthetic local NTFS; no A1/desktop UI/renderer/SMB/release gate"}));
}

#[test]
#[ignore = "only exact owned child and kernel mutex references; no user process or drive"]
fn bootstrap_proves_same_kernel_lease_and_parent_loss_exit() {
    use binary_io::{Frame, read_frame, write_frame};
    use protocol::Header;
    let fixture = fixture::Fixture::new("lease");
    let digest = fixture::digest();
    let lease = NativeDomainOwnerLease::acquire(&digest).unwrap();
    let mut child = fixture::OwnedChild::spawn();
    let value = lease.duplicate_for_child(&child.child).unwrap();
    let generation = fixture::digest();
    write_frame(
        child.stdin.as_mut().unwrap(),
        &Frame::control(Header::Bootstrap {
            version: protocol::VERSION,
            generation: generation.clone(),
            source: digest.clone(),
            child_lease: value,
        }),
    )
    .unwrap();
    let ready: Frame<Header> = read_frame(&mut child.stdout).unwrap().unwrap();
    assert!(matches!(ready.header, Header::Ready { pid, .. } if pid == child.child.id()));
    drop(lease);
    assert!(matches!(
        NativeDomainOwnerLease::acquire(&digest),
        Err(NativeError::Conflict)
    ));
    // Parent loss is stdin EOF, not killing Explorer or fabricating child exit.
    drop(child.stdin.take());
    let exit = child.wait_exit();
    assert_eq!(exit.code(), Some(70));
    drop(NativeDomainOwnerLease::acquire(&digest).unwrap());

    let a_digest = fixture::digest();
    let b_digest = fixture::digest();
    let a = NativeDomainOwnerLease::acquire(&a_digest).unwrap();
    let b = NativeDomainOwnerLease::acquire(&b_digest).unwrap();
    let mut wrong = fixture::OwnedChild::spawn();
    let a_value = a.duplicate_for_child(&wrong.child).unwrap();
    write_frame(
        wrong.stdin.as_mut().unwrap(),
        &Frame::control(Header::Bootstrap {
            version: protocol::VERSION,
            generation: fixture::digest(),
            source: b_digest,
            child_lease: a_value,
        }),
    )
    .unwrap();
    let result: Option<Frame<Header>> = read_frame(&mut wrong.stdout).unwrap();
    assert!(
        result.is_none(),
        "same name availability cannot substitute a different kernel object"
    );
    assert_eq!(wrong.wait_exit().code(), Some(70));
    drop(a);
    drop(b);
    fixture.write_report("lease-results.json", &serde_json::json!({"same_kernel_binding":true,"lease_held_by_child_only":true,
        "parent_eof_actual_exit":70,"mismatched_object_rejected":true,"source":"actual production protocol/worker and native DuplicateHandle/CompareObjectHandles"}));
}

#[test]
#[ignore = "owned native worker read timeout; a display timeout never refunds active OS budget"]
fn read_timeout_retains_active_slot_until_completion() {
    let fixture = fixture::Fixture::new("timeout");
    let root = fixture.directory("files");
    let lease = Arc::new(NativeDomainOwnerLease::acquire(&fixture::digest()).unwrap());
    let mut config = FileWorkerConfig::new(fixture::executable());
    config.read_timeout = Duration::from_millis(150);
    let worker = NativeWorker::launch(config, lease).unwrap();
    let monitor = worker.lifecycle_monitor();
    let view = worker.open_view();
    let held = worker.open_connected(&root, None, Some(&view)).unwrap();
    let start = Instant::now();
    assert_eq!(held.proof_read_delay(900), Err(NativeError::Unavailable));
    let timeout_us = start.elapsed().as_micros();
    fixture::until(Duration::from_millis(500), || {
        worker.snapshot().active_reads == 1
    });
    assert_eq!(worker.snapshot().process.phase, ProcessPhase::Running);
    fixture::until(Duration::from_secs(2), || {
        worker.snapshot().active_reads == 0
    });
    assert!(held.list_page(0, 128).unwrap().0.is_empty());
    drop(held);
    drop(worker);
    fixture::until(Duration::from_secs(3), || monitor.threads_finished());
    fixture.write_report("timeout-results.json", &serde_json::json!({"display_timeout_us":timeout_us,"actual_delay_ms":900,
        "active_slot_retained_after_timeout":true,"old_reply_did_not_corrupt_live_view":true,"remaining_host_threads":0}));
}
