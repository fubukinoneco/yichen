use super::*;

struct Fixture {
    worker: Arc<NativeWorker>,
    data: mpsc::Receiver<Frame<Header>>,
    _controls: mpsc::Receiver<Header>,
    _wake: mpsc::Receiver<()>,
}

impl Fixture {
    fn new() -> Self {
        let (controls, control_rx) = mpsc::sync_channel(32);
        let (data, data_rx) = mpsc::sync_channel(16);
        let (wake, wake_rx) = mpsc::sync_channel(32);
        let generation = "current-generation".to_owned();
        let core = Arc::new(Core {
            config: FileWorkerConfig::new(PathBuf::from("unused-test-executable")),
            source: "current-source".into(),
            started: Instant::now(),
            state: Mutex::new(State {
                process: ManagedProcessSnapshot {
                    process_id: ManagedProcessId::new("native.local.files").unwrap(),
                    desired: DesiredProcessState::Running,
                    phase: ProcessPhase::Running,
                    health: ProcessHealth::Healthy,
                    operating_system_pid: None,
                    restart_attempts_in_window: 0,
                    next_restart_at_ms: None,
                    stop_reason: None,
                    last_exit: None,
                },
                generation: Some(generation.clone()),
                connection: Some(Connection { generation, pid: 0, controls, data, wake: wake.clone() }),
                pending: BTreeMap::new(),
                release: BTreeMap::new(),
                execution: ExecutionStatus::default(),
                lost: false,
                ready: true,
                heartbeat: Instant::now(),
            }),
            changed: Condvar::new(),
            next_request: AtomicU64::new(1),
            next_view: AtomicU64::new(1),
            desired_running: AtomicBool::new(true),
            restart_requested: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            wake,
            threads: Arc::new(thread_ownership::Counts::default()),
            supervisor: Mutex::new(None),
        });
        Self { worker: Arc::new(NativeWorker { core }), data: data_rx, _controls: control_rx, _wake: wake_rx }
    }

    fn cap(&self) -> Cap {
        Cap { generation: "current-generation".into(), source: "current-source".into(),
            root: "a".repeat(64), id: 1, kind: crate::protocol::Kind::Directory }
    }
}

#[test]
fn read_view_rebinding_preserves_the_original_cap_without_native_dispatch_or_view_close() {
    let fixture = Fixture::new();
    let previous = fixture.worker.open_view();
    let next = fixture.worker.open_view();
    let cap = fixture.cap();
    fixture.worker.validate_directory_read_view(&cap, &previous, &next).unwrap();
    assert!(!previous.is_closed() && !next.is_closed());
    assert_eq!(fixture.worker.core.next_request.load(Ordering::Acquire), 1);
    assert!(matches!(fixture.data.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let state = fixture.worker.core.state.lock().unwrap();
    assert!(state.pending.is_empty() && state.release.is_empty());
    assert_eq!(state.generation.as_deref(), Some(cap.generation.as_str()));
    drop(state);

    previous.close();
    assert_eq!(fixture.worker.validate_directory_read_view(&cap, &previous, &next), Err(NativeError::Unavailable));
    let following = fixture.worker.open_view();
    fixture.worker.validate_directory_read_view(&cap, &next, &following).unwrap();
    assert!(matches!(fixture.data.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn read_view_rebinding_rejects_foreign_closed_or_noncurrent_directory_ownership() {
    let fixture = Fixture::new();
    let previous = fixture.worker.open_view();
    let next = fixture.worker.open_view();
    let cap = fixture.cap();
    let other = Fixture::new();
    let foreign = other.worker.open_view();
    assert_eq!(fixture.worker.validate_directory_read_view(&cap, &previous, &foreign), Err(NativeError::Unavailable));
    assert_eq!(fixture.worker.validate_directory_read_view(&cap, &foreign, &next), Err(NativeError::Unavailable));
    let closed = fixture.worker.open_view();
    closed.close();
    assert_eq!(fixture.worker.validate_directory_read_view(&cap, &previous, &closed), Err(NativeError::Unavailable));

    for change in 0..5 {
        let mut invalid = cap.clone();
        match change {
            0 => invalid.generation = "old-generation".into(),
            1 => invalid.source = "other-source".into(),
            2 => invalid.id = 0,
            3 => invalid.root = "not-a-root-proof".into(),
            _ => invalid.kind = crate::protocol::Kind::File,
        }
        assert_eq!(fixture.worker.validate_directory_read_view(&invalid, &previous, &next), Err(NativeError::Unavailable));
    }
    for change in 0..4 {
        let mut state = fixture.worker.core.state.lock().unwrap();
        match change {
            0 => state.process.phase = ProcessPhase::Starting,
            1 => state.ready = false,
            2 => state.lost = true,
            _ => { state.release.insert(cap.id, cap.clone()); }
        }
        drop(state);
        assert_eq!(fixture.worker.validate_directory_read_view(&cap, &previous, &next), Err(NativeError::Unavailable));
        let mut state = fixture.worker.core.state.lock().unwrap();
        state.process.phase = ProcessPhase::Running;
        state.ready = true;
        state.lost = false;
        state.release.clear();
    }
    fixture.worker.core.desired_running.store(false, Ordering::Release);
    assert_eq!(fixture.worker.validate_directory_read_view(&cap, &previous, &next), Err(NativeError::Unavailable));
    assert!(matches!(fixture.data.try_recv(), Err(mpsc::TryRecvError::Empty)));
}
