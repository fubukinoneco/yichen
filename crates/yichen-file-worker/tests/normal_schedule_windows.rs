#![cfg(windows)]

#[allow(dead_code)]
#[path = "support/native_fixture.rs"]
mod native_fixture;

use native_fixture::{Fixture, digest, until};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};
use yichen_file_native::{NativeDirectory, NativeDomainOwnerLease, ObjectSnapshot};
use yichen_file_worker::{FILE_WORKER_PROTOCOL_VERSION, FileWorkerConfig, NativeWorker};

fn describe(snapshot: ObjectSnapshot) -> serde_json::Value {
    serde_json::json!({
        "identity": format!("{:?}", snapshot.identity),
        "directory": snapshot.directory,
        "length": snapshot.length,
        "creation_time": snapshot.creation_time,
        "last_write_time": snapshot.last_write_time,
        "change_time": snapshot.change_time,
        "attributes": snapshot.attributes,
    })
}

#[test]
fn normal_worker_independent_file_reads_and_actual_cap_reclamation() {
    let fixture = Fixture::new("read-key-gc-normal");
    let root = fixture.directory("controlled");
    let bytes_a: Vec<_> = (0..8_192).map(|i| (i % 251) as u8).collect();
    let bytes_b: Vec<_> = (0..8_192).map(|i| (i % 241) as u8).collect();
    for (name, bytes) in [("a.bin", &bytes_a), ("b.bin", &bytes_b)] {
        fs::write(root.path.join(name), bytes).unwrap();
    }
    for index in 0..8 {
        fs::write(root.path.join(format!("released-{index}.bin")), [index as u8; 16]).unwrap();
    }
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE")
        .expect("explicit staged production worker path"));
    let lease = Arc::new(NativeDomainOwnerLease::acquire(&digest()).unwrap());
    let started = Instant::now();
    let worker = NativeWorker::launch(FileWorkerConfig::production(executable), lease.clone()).unwrap();
    let lifecycle = worker.lifecycle();
    let launch_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let direct = NativeDirectory::open_connected(&root).unwrap();
    let remote = worker.open_connected(&root, Some(direct.identity_scheme()), None).unwrap();
    let direct_root = direct.snapshot().unwrap();
    assert_eq!(remote.snapshot().unwrap(), direct_root);
    let direct_a = direct.open_file(OsStr::new("a.bin"), false).unwrap().snapshot().unwrap();
    let direct_b = direct.open_file(OsStr::new("b.bin"), false).unwrap().snapshot().unwrap();
    let mut file_a = remote.open_file(OsStr::new("a.bin"), false).unwrap();
    let mut file_b = remote.open_file(OsStr::new("b.bin"), false).unwrap();
    assert_eq!(file_a.snapshot().unwrap(), direct_a);
    assert_eq!(file_b.snapshot().unwrap(), direct_b);

    let started = Instant::now();
    for index in 0..8 {
        drop(remote.open_file(OsStr::new(&format!("released-{index}.bin")), false).unwrap());
    }
    let barrier = Arc::new(Barrier::new(3));
    let a_start = barrier.clone();
    let b_start = barrier.clone();
    let a = thread::spawn(move || {
        a_start.wait();
        let mut actual = Vec::new();
        for offset in (0..8_192).step_by(2_048) {
            actual.extend(file_a.read_range(direct_a, offset, 2_048).unwrap());
        }
        assert_eq!(file_a.snapshot().unwrap(), direct_a);
        (file_a, actual)
    });
    let b = thread::spawn(move || {
        b_start.wait();
        let mut actual = Vec::new();
        for offset in (0..8_192).step_by(2_048) {
            actual.extend(file_b.read_range(direct_b, offset, 2_048).unwrap());
        }
        assert_eq!(file_b.snapshot().unwrap(), direct_b);
        (file_b, actual)
    });
    barrier.wait();
    let (file_a, actual_a) = a.join().unwrap();
    let (file_b, actual_b) = b.join().unwrap();
    assert_eq!(actual_a, bytes_a);
    assert_eq!(actual_b, bytes_b);
    until(Duration::from_secs(5), || worker.snapshot().retained_objects == 3);
    let live_after_gc = worker.snapshot();
    let read_and_gc_ms = started.elapsed().as_secs_f64() * 1_000.0;

    // Effects still use the original single effect lane. No GC dispatch can
    // make a live object count as destroyed or replace a native proof.
    let mut effect = remote.create_file("fifo-after-gc.bin").unwrap();
    effect.write_range(0, b"native-tail").unwrap();
    effect.sync().unwrap();
    let actual_effect = effect.snapshot().unwrap();
    assert_eq!(actual_effect.length, 11);
    assert_eq!(effect.read_range(actual_effect, 0, 11).unwrap(), b"native-tail");
    assert_eq!(fs::read(root.path.join("fifo-after-gc.bin")).unwrap(), b"native-tail");
    assert_eq!(file_a.snapshot().unwrap(), direct_a);
    assert_eq!(file_b.snapshot().unwrap(), direct_b);
    drop(effect);
    drop(file_a);
    drop(file_b);
    drop(remote);
    let close_started = Instant::now();
    until(Duration::from_secs(5), || {
        let status = worker.snapshot();
        status.retained_objects == 0 && status.active_reads == 0 && !status.active_write
            && status.queued_reads == 0 && status.queued_writes == 0
    });
    let cap_release_ms = close_started.elapsed().as_secs_f64() * 1_000.0;
    let exit_started = Instant::now();
    worker.request_stop();
    assert!(worker.wait_stopped(Duration::from_secs(5)));
    assert!(lifecycle.actual_exit());
    let actual_exit_ms = exit_started.elapsed().as_secs_f64() * 1_000.0;
    drop(worker);
    until(Duration::from_secs(5), || {
        let status = lifecycle.snapshot();
        status.host_io_threads == 0 && status.host_supervisor_threads == 0
    });
    let final_status = lifecycle.snapshot();
    let threads_reclaimed_ms = exit_started.elapsed().as_secs_f64() * 1_000.0;
    drop(direct);
    drop(lease);
    fixture.write_report("read-key-gc-results.json", &serde_json::json!({
        "protocol_version": FILE_WORKER_PROTOCOL_VERSION,
        "production_build": true,
        "worker_proof": false,
        "read_diagnostics": false,
        "native_slow_close_injected": false,
        "source": "normal production worker, synthetic local files; scheduling and slow-tail isolation separately proved by unit barriers",
        "launch_ms": launch_ms,
        "read_and_gc_ms": read_and_gc_ms,
        "raw_read_bytes": actual_a.len() + actual_b.len(),
        "range_calls": 8,
        "bytes_per_call": 2_048,
        "released_transient_caps": 8,
        "retained_live_objects_after_gc": live_after_gc.retained_objects,
        "root": describe(direct_root),
        "file_a": describe(direct_a),
        "file_b": describe(direct_b),
        "file_a_sha256": format!("{:x}", Sha256::digest(&actual_a)),
        "file_b_sha256": format!("{:x}", Sha256::digest(&actual_b)),
        "effect": describe(actual_effect),
        "effect_readback_bytes": 11,
        "cap_release_ms": cap_release_ms,
        "retained_objects_before_stop": final_status.retained_objects,
        "actual_exit": lifecycle.actual_exit(),
        "actual_exit_ms": actual_exit_ms,
        "host_threads_reclaimed_ms": threads_reclaimed_ms,
        "host_io_threads": final_status.host_io_threads,
        "host_supervisor_threads": final_status.host_supervisor_threads,
    }));
}
