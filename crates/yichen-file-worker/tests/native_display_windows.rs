#![cfg(all(windows, feature = "read-diagnostics"))]

#[allow(dead_code)]
#[path = "support/native_fixture.rs"]
mod native_fixture;

use native_fixture::{Fixture, digest, until};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use yichen_file_native::{
    ConnectedRoot, NativeDirectory, NativeDomainOwnerLease, NativeEntry, NativeError,
    ObjectSnapshot, WindowsIdentityScheme, DISPLAY_LIST_PAGE_LIMIT, observe_native_reads,
};
use yichen_file_worker::{
    FILE_WORKER_PROTOCOL_VERSION, FileWorkerConfig, NativeWorker, NativeWorkerLifecycle,
    observe_worker_reads,
};

const ROWS: usize = 20_000;
const PAGES: usize = (ROWS + DISPLAY_LIST_PAGE_LIMIT - 1) / DISPLAY_LIST_PAGE_LIMIT;
const SECOND_NATIVE_PAGE: usize = 37;
const SECOND_NATIVE_PAGES: usize = (ROWS + SECOND_NATIVE_PAGE - 1) / SECOND_NATIVE_PAGE;

struct OwnedDisplayWorker {
    worker: Option<Arc<NativeWorker>>,
    lifecycle: NativeWorkerLifecycle,
    stop_started: bool,
}

impl OwnedDisplayWorker {
    fn launch(executable: PathBuf) -> Self {
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&digest()).unwrap());
        let mut lifecycle = None;
        let launched = NativeWorker::launch_observed(FileWorkerConfig::production(executable), lease, |observed| {
            lifecycle = Some(observed);
            Ok(())
        });
        let mut owned = Self {
            worker: launched.as_ref().ok().cloned(),
            lifecycle: lifecycle.expect("existing observer is registered before an owned child can spawn"),
            stop_started: false,
        };
        if let Err(error) = launched {
            let stopped = owned.stop();
            panic!("owned normal ABI14 startup failed: {error:?}; actual terminal={stopped}");
        }
        owned
    }

    fn stop(&mut self) -> bool {
        self.stop_started = true;
        let deadline = Instant::now() + Duration::from_secs(10);
        self.lifecycle.request_stop();
        drop(self.worker.take());
        let exited = self.lifecycle.wait_stopped_until(deadline);
        loop {
            let status = self.lifecycle.snapshot();
            let stopped = exited && self.lifecycle.actual_exit()
                && status.host_io_threads == 0 && status.host_supervisor_threads == 0;
            if stopped || Instant::now() >= deadline {
                println!("NATIVE_DISPLAY owned terminal={stopped} snapshot={status:?}");
                return stopped;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedDisplayWorker {
    fn drop(&mut self) {
        if !self.stop_started { let _ = self.stop(); }
    }
}

fn owned_fixture() -> (Fixture, ConnectedRoot) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    assert_eq!(workspace, PathBuf::from("I:\\yichen").canonicalize().unwrap(), "exact approved workspace");
    let approved = workspace.join(".validation/r5-20261013/owned-drive");
    let anchor = NativeDirectory::open_trusted(&approved).expect("existing approved I: folder, every component no-reparse");
    let parent = anchor.snapshot().unwrap();
    assert!(parent.directory && parent.creation_time > 0 && parent.identity.id128_parts().is_some());
    let root = approved.join(format!("native-display-{}", digest()));
    fs::create_dir(&root).expect("fresh nonce child only; never recreate an old fixture");
    let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(approved.canonicalize().unwrap().as_path()));
    let fixture = Fixture { root };
    let connected = fixture.directory("entries");
    let child = NativeDirectory::open_trusted(&connected.path).unwrap();
    assert_eq!(child.snapshot().unwrap().identity.volume(), parent.identity.volume());
    for index in 0..ROWS - 1 {
        fs::OpenOptions::new().write(true).create_new(true)
            .open(connected.path.join(format!("file-{index:05}.bin"))).unwrap();
    }
    fs::create_dir(connected.path.join("unentered")).unwrap();
    fs::write(connected.path.join("unentered/body.bin"), b"synthetic marker; never enumerate or read this body").unwrap();
    drop(child);
    drop(anchor);
    println!("NATIVE_DISPLAY owned synthetic fixture retained: {}", fixture.root.display());
    (fixture, connected)
}

fn collect_page(actual: &mut BTreeMap<OsString, ObjectSnapshot>, page: (Vec<NativeEntry>, bool), limit: usize) -> bool {
    let (entries, more) = page;
    assert!(!entries.is_empty() && entries.len() <= limit);
    if more { assert_eq!(entries.len(), limit, "a non-final cursor page retains the current-layer metadata tail"); }
    for entry in entries {
        let (volume, full_id) = entry.snapshot.identity.id128_parts().expect("actual full ID128 display metadata");
        assert!(volume != 0 && full_id != [0; 16] && entry.snapshot.creation_time > 0);
        assert_eq!(entry.snapshot.directory, entry.name == "unentered");
        if !entry.snapshot.directory { assert_eq!(entry.snapshot.length, 0); }
        assert!(actual.insert(entry.name, entry.snapshot).is_none(), "each current-level alias is returned exactly once");
        assert!(actual.len() <= ROWS);
    }
    more
}

fn check_complete(actual: &BTreeMap<OsString, ObjectSnapshot>) {
    let mut names: BTreeSet<_> = (0..ROWS - 1).map(|index| OsString::from(format!("file-{index:05}.bin"))).collect();
    names.insert("unentered".into());
    assert_eq!(actual.len(), ROWS);
    assert_eq!(actual.keys().cloned().collect::<BTreeSet<_>>(), names);
    assert_eq!(actual.values().map(|row| row.identity.id128_parts().unwrap()).collect::<BTreeSet<_>>().len(), ROWS);
}

#[test]
#[ignore = "fresh nonce child under exact approved I: owned-drive and matching normal ABI14 worker; native-only, no Y alias/PG/A1/domain/GUI"]
fn native_only_twenty_thousand_display_rows_keep_scoped_cursors_and_owned_worker_exit() {
    assert_eq!(FILE_WORKER_PROTOCOL_VERSION, 14);
    assert_eq!((DISPLAY_LIST_PAGE_LIMIT, PAGES), (64, 313));
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("exact fresh normal ABI14 worker executable"));
    assert!(executable.is_absolute() && executable.is_file());
    let (fixture, connected) = owned_fixture();
    let (opened, open_counts) = observe_native_reads(|| {
        NativeDirectory::open_browse_connected_with_scheme(&connected,
            Some(WindowsIdentityScheme::WindowsFileId128))
    });
    let directory = opened.unwrap_or_else(|error| {
        panic!("owned ID128 browse open failed before normal-worker launch: {error:?}; native counts={open_counts:?}")
    });
    let ((expected_root, expected_rows, native_pages, capture_usage, first_page_ms), native_counts) = observe_native_reads(|| {
        assert!(directory.is_browse_read_only());
        let expected_root = directory.snapshot().unwrap();
        let continuity = directory.continuity_evidence().unwrap();
        assert_eq!(continuity.profile.provider, yichen_file_native::WindowsSourceProvider::LocalKernelVolume);
        let first_a_started = Instant::now();
        let mut a = directory.open_display_cursor().unwrap();
        let usage_a = a.diagnostic_snapshot_usage();
        let first_a = a.next_page(DISPLAY_LIST_PAGE_LIMIT).unwrap();
        let first_a_ms = first_a_started.elapsed().as_millis();
        let first_b_started = Instant::now();
        let mut b = directory.open_display_cursor().unwrap();
        let usage_b = b.diagnostic_snapshot_usage();
        let first_b = b.next_page(SECOND_NATIVE_PAGE).unwrap();
        let first_b_ms = first_b_started.elapsed().as_millis();
        for usage in [usage_a, usage_b] {
            assert_eq!(usage.0, ROWS); assert!(usage.2);
            assert!(usage.1 <= yichen_file_native::DISPLAY_SNAPSHOT_BYTE_LIMIT);
        }
        println!("NATIVE_DISPLAY first_capture_a_rows={} first_capture_a_bytes={} first_page_a_ms={first_a_ms} first_capture_b_rows={} first_capture_b_bytes={} first_page_b_ms={first_b_ms}",
            usage_a.0, usage_a.1, usage_b.0, usage_b.1);
        let mut rows_a = BTreeMap::new(); let mut rows_b = BTreeMap::new();
        let mut more_a = collect_page(&mut rows_a, first_a, DISPLAY_LIST_PAGE_LIMIT);
        let mut more_b = collect_page(&mut rows_b, first_b, SECOND_NATIVE_PAGE);
        let mut pages_a = 1; let mut pages_b = 1;
        for _ in 0..SECOND_NATIVE_PAGES {
            if more_a {
                more_a = collect_page(&mut rows_a, a.next_page(DISPLAY_LIST_PAGE_LIMIT).unwrap(), DISPLAY_LIST_PAGE_LIMIT);
                pages_a += 1;
            }
            if more_b {
                more_b = collect_page(&mut rows_b, b.next_page(SECOND_NATIVE_PAGE).unwrap(), SECOND_NATIVE_PAGE);
                pages_b += 1;
            }
            if !more_a && !more_b { break; }
        }
        assert!(!more_a && !more_b, "two finite independent current-layer continuations terminate");
        assert_eq!((pages_a, pages_b), (PAGES, SECOND_NATIVE_PAGES));
        check_complete(&rows_a); check_complete(&rows_b);
        assert_eq!(rows_a, rows_b);
        assert!(!a.diagnostic_snapshot_usage().2 && !b.diagnostic_snapshot_usage().2,
            "finished cursors have already released retained layer metadata");
        (expected_root, rows_a, (pages_a, pages_b), [usage_a.1, usage_b.1], [first_a_ms, first_b_ms])
    });
    drop(directory);
    assert_eq!(native_counts.observed_directory_records, (ROWS * 2) as u64);
    assert!(native_counts.enumeration_api_requests > 0 && native_counts.enumeration_api_requests < 512,
        "two linear OS scans, not restart-and-skip prefixes");
    assert_eq!(native_counts.data_read_requests, 0);
    assert_eq!(native_counts.enumerated_directories, vec![expected_root.identity], "only the exact entered directory, never its child");

    let mut owned = OwnedDisplayWorker::launch(executable.clone());
    let worker = owned.worker.as_ref().unwrap().clone();
    let initial = worker.snapshot();
    let worker_pid = initial.process.operating_system_pid.expect("actual owned normal worker PID");
    assert!(worker_pid > 0 && worker_pid != std::process::id());
    assert_eq!(initial.process.restart_attempts_in_window, 0);
    let ((pages_a, pages_b, peak_caps, worker_capture_ms), worker_counts) = observe_worker_reads(|| {
        let view_a = worker.open_view(); let view_b = worker.open_view();
        let root_a = worker.open_connected(&connected, Some(WindowsIdentityScheme::WindowsFileId128), Some(&view_a)).unwrap();
        let root_b = worker.open_connected(&connected, Some(WindowsIdentityScheme::WindowsFileId128), Some(&view_b)).unwrap();
        for root in [&root_a, &root_b] {
            assert!(root.is_browse_read_only());
            assert_eq!(root.snapshot().unwrap(), expected_root);
            let continuity = root.continuity_evidence().unwrap();
            assert_eq!(continuity.profile.provider, yichen_file_native::WindowsSourceProvider::LocalKernelVolume);
        }
        let capture_a_started = Instant::now();
        let mut a = root_a.open_display_cursor().unwrap();
        let capture_a_ms = capture_a_started.elapsed().as_millis();
        let capture_b_started = Instant::now();
        let mut b = root_b.open_display_cursor().unwrap();
        let capture_b_ms = capture_b_started.elapsed().as_millis();
        println!("NATIVE_DISPLAY normal_worker_capture_a_ms={capture_a_ms} normal_worker_capture_b_ms={capture_b_ms} child_retained_bytes=not_exposed_by_normal_ABI");
        let mut rows_a = BTreeMap::new(); let mut rows_b = BTreeMap::new();
        let mut pages_b = 0; let mut more_b = true; let mut peak_caps = 0;
        for index in 0..PAGES {
            let more_a = collect_page(&mut rows_a, a.next_page(DISPLAY_LIST_PAGE_LIMIT).unwrap(), DISPLAY_LIST_PAGE_LIMIT);
            assert_eq!(more_a, index + 1 < PAGES);
            if index % 4 == 0 {
                more_b = collect_page(&mut rows_b, b.next_page(DISPLAY_LIST_PAGE_LIMIT).unwrap(), DISPLAY_LIST_PAGE_LIMIT);
                pages_b += 1;
                assert!(more_b, "the second view deliberately retains its independent metadata tail");
            }
            let retained = worker.snapshot().retained_objects;
            assert!(retained <= 4, "20k observations never allocate one worker cap per row");
            peak_caps = peak_caps.max(retained);
        }
        check_complete(&rows_a);
        assert_eq!(rows_a, expected_rows);
        assert!(rows_b.len() < ROWS);
        until(Duration::from_secs(5), || worker.snapshot().retained_objects == 4);
        peak_caps = peak_caps.max(worker.snapshot().retained_objects);
        view_a.close();
        assert_eq!(a.next_page(DISPLAY_LIST_PAGE_LIMIT).err(), Some(NativeError::Unavailable));
        assert_eq!(root_a.snapshot().err(), Some(NativeError::Unavailable));
        drop(a); drop(root_a); drop(view_a);
        until(Duration::from_secs(5), || worker.snapshot().retained_objects == 2);
        while more_b && pages_b < PAGES {
            more_b = collect_page(&mut rows_b, b.next_page(DISPLAY_LIST_PAGE_LIMIT).unwrap(), DISPLAY_LIST_PAGE_LIMIT);
            pages_b += 1;
            assert!(worker.snapshot().retained_objects <= 2);
        }
        assert!(!more_b);
        assert_eq!(pages_b, PAGES);
        check_complete(&rows_b);
        assert_eq!(rows_b, expected_rows, "closing A neither advances nor cancels B's independent display cursor");
        view_b.close();
        assert_eq!(b.next_page(DISPLAY_LIST_PAGE_LIMIT).err(), Some(NativeError::Unavailable));
        drop(b); drop(root_b); drop(view_b);
        until(Duration::from_secs(5), || {
            let status = worker.snapshot();
            status.retained_objects == 0 && status.active_reads == 0 && !status.active_write
                && status.queued_reads == 0 && status.queued_writes == 0
        });
        (PAGES, pages_b, peak_caps, [capture_a_ms, capture_b_ms])
    });
    assert_eq!((worker_counts.commands.root_opens, worker_counts.commands.display_cursor_opens), (2, 2));
    assert_eq!(worker_counts.commands.display_page_requests, (PAGES * 2) as u64);
    assert_eq!((worker_counts.commands.directory_opens, worker_counts.commands.file_opens, worker_counts.commands.range_reads,
        worker_counts.commands.metadata_batches, worker_counts.commands.list_requests), (0, 0, 0, 0, 0));
    assert_eq!(peak_caps, 4);
    let before_stop = worker.snapshot();
    assert_eq!(before_stop.process.operating_system_pid, Some(worker_pid));
    assert_eq!(before_stop.process.restart_attempts_in_window, 0);
    assert_eq!(before_stop.retained_objects, 0);
    drop(worker);
    assert!(owned.stop(), "the owned child and host IO/supervisor threads must actually terminate");
    let terminal = owned.lifecycle.snapshot();
    assert!(owned.lifecycle.actual_exit());
    assert_eq!((terminal.host_io_threads, terminal.host_supervisor_threads), (0, 0));
    fixture.write_report("native-display-results.json", &serde_json::json!({
        "protocol_version": FILE_WORKER_PROTOCOL_VERSION, "normal_worker": executable, "worker_pid": worker_pid,
        "production_build_admission": true, "rows": ROWS, "worker_view_pages": [pages_a, pages_b],
        "direct_native_pages": [native_pages.0, native_pages.1],
        "direct_first_capture_retained_bytes": capture_usage, "direct_first_page_ms": first_page_ms,
        "normal_worker_capture_ms": worker_capture_ms,
        "normal_worker_retained_bytes": "not exposed by normal ABI; direct native bytes are not child telemetry",
        "fresh_captures_per_pair": 2, "cross_cursor_metadata_cache": false,
        "direct_native_os_enumeration_requests": native_counts.enumeration_api_requests,
        "direct_native_records": native_counts.observed_directory_records,
        "direct_native_body_reads": native_counts.data_read_requests,
        "direct_native_enumerated_entities": native_counts.enumerated_directories.len(),
        "normal_worker_host_commands": worker_counts.commands,
        "normal_child_native_telemetry": "disabled by production admission; host commands are not child OS counters",
        "peak_worker_caps": peak_caps, "worker_caps_before_stop": before_stop.retained_objects,
        "actual_exit": owned.lifecycle.actual_exit(), "host_io_threads": terminal.host_io_threads,
        "host_supervisor_threads": terminal.host_supervisor_threads,
        "scope": "native cursor and NativeWorker readonly ReadViews only; not domain, A1, root enrollment, authority-ref TTL, file-window refs, GUI, shared-files or network acceptance"
    }));
}
