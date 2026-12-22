#![cfg(all(windows, feature = "worker-proof"))]

use std::{fs, path::PathBuf, sync::Arc, thread, time::{Duration, Instant}};
use yichen_file_native::{ConnectedRoot, NativeDomainOwnerLease, NativeError};
use yichen_file_worker::{FileWorkerConfig, NativeWorker};
use yichen_runtime::ProcessPhase;

#[allow(dead_code)]
#[path = "support/native_fixture.rs"]
mod fixture;

struct SyncFixture {
    worker: Arc<NativeWorker>,
    root: ConnectedRoot,
    body: PathBuf,
}

impl SyncFixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("yichen-effect-progress-{}", fixture::digest()));
        fs::create_dir(&path).unwrap();
        let root = ConnectedRoot {
            source: path.as_os_str().to_owned(), path: path.clone(),
            label: "Synthetic".into(), network: false,
        };
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&fixture::digest()).unwrap());
        let mut lifecycle = None;
        let worker = NativeWorker::launch_observed(
            FileWorkerConfig::new(fixture::executable()), lease, |value| {
                lifecycle = Some(value);
                Ok(())
            },
        ).unwrap_or_else(|error| panic!("worker bootstrap: {error:?}; {:?}", lifecycle.map(|v| v.snapshot())));
        Self { worker, root, body: path.join("proof.bin") }
    }
}

impl Drop for SyncFixture {
    fn drop(&mut self) {
        let monitor = self.worker.lifecycle_monitor();
        self.worker.request_stop();
        let deadline = Duration::from_secs(3);
        assert!(self.worker.wait_stopped(deadline), "fixture child was not reaped");
        assert_eq!(monitor.snapshot().process.operating_system_pid, None);
    }
}

#[test]
fn active_sync_stalls_while_pong_continues_then_exits_without_replaying() {
    let fixture = SyncFixture::new();
    let root = fixture.worker.open_connected(&fixture.root, None, None).unwrap();
    let mut file = root.create_file("proof.bin").unwrap();
    file.write_range(0, b"original bytes").unwrap();
    let generation = fixture.worker.snapshot().generation;
    let started = Instant::now();
    let outcome = thread::scope(|scope| {
        let operation = scope.spawn(|| file.proof_sync_delay(6_000));
        fixture::until(Duration::from_secs(2), || fixture.worker.snapshot().active_write);
        assert_eq!(fixture.worker.snapshot().process.phase, ProcessPhase::Running);
        assert!(root.snapshot().is_ok(), "the executor control and read lanes still respond");
        operation.join().unwrap()
    });
    assert_eq!(outcome, Err(NativeError::EffectUncertain));
    assert!(started.elapsed() < Duration::from_secs(5), "Pong cannot extend the write deadline");
    let after = fixture.worker.snapshot();
    assert_eq!(
        after.process.last_exit.unwrap().diagnostic_code.as_deref(),
        Some("native.file.effect_progress_timed_out"),
    );
    assert_eq!(fs::read(&fixture.body).unwrap(), b"original bytes");
    fixture::until(Duration::from_secs(4), || {
        let current = fixture.worker.snapshot();
        current.process.phase == ProcessPhase::Running && current.generation != generation
    });
    assert_eq!(file.sync(), Err(NativeError::Unavailable), "old object must not dispatch to a new child");
    assert_eq!(fs::read(&fixture.body).unwrap(), b"original bytes");
}

#[test]
fn late_original_reply_wins_and_an_unscheduled_write_does_not_start_its_clock() {
    let fixture = SyncFixture::new();
    let root = fixture.worker.open_connected(&fixture.root, None, None).unwrap();
    let mut first = root.create_file("proof.bin").unwrap();
    first.write_range(0, b"unchanged").unwrap();
    let second = root.create_file("queued.bin").unwrap();
    let generation = fixture.worker.snapshot().generation;
    let view = fixture.worker.open_view();
    thread::scope(|scope| {
        let first = scope.spawn(|| first.proof_sync_delay(1_600));
        fixture::until(Duration::from_secs(2), || fixture.worker.snapshot().active_write);
        let second = scope.spawn(|| second.proof_sync_delay(1_600));
        fixture::until(Duration::from_secs(2), || fixture.worker.snapshot().queued_writes == 1);
        view.close();
        view.close();
        assert_eq!(first.join().unwrap(), Ok(()));
        assert_eq!(second.join().unwrap(), Ok(()));
    });
    let after = fixture.worker.snapshot();
    assert_eq!(after.generation, generation);
    assert!(after.process.last_exit.is_none());
    assert_eq!(fs::read(&fixture.body).unwrap(), b"unchanged");
}
