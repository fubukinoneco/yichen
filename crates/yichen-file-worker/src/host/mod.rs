use crate::{
    binary_io::Frame,
    handles::RemoteDirectory,
    protocol::{Cap, Command, ExecutionStatus, Header, Value, ViewKey},
    wire::Root,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use yichen_file_native::{
    ConnectedRoot, LogicalDrive, NativeDomainOwnerLease, NativeError, WindowsIdentityScheme,
};
use yichen_runtime::{
    DesiredProcessState, ManagedProcessId, ManagedProcessSnapshot, ProcessHealth, ProcessPhase,
    RestartPolicy,
};

mod effect_progress;
mod pending;
mod supervision;
mod thread_ownership;

#[derive(Clone)]
pub struct FileWorkerConfig {
    pub executable: PathBuf,
    pub read_timeout: Duration,
    pub startup_timeout: Duration,
    pub restart_policy: RestartPolicy,
    pub require_production_build: bool,
}
impl FileWorkerConfig {
    pub fn new(executable: PathBuf) -> Self {
        Self {
            executable,
            read_timeout: Duration::from_secs(15),
            startup_timeout: Duration::from_secs(5),
            restart_policy: RestartPolicy::limited(3, 60_000, 250, 1_000)
                .expect("fixed limited policy"),
            require_production_build: false,
        }
    }
    pub fn production(executable: PathBuf) -> Self {
        Self { require_production_build: true, ..Self::new(executable) }
    }

    /// Resolves only the fixed Windows program layout. Other platform layouts
    /// require their own audited implementation; this type is Windows-only.
    pub fn production_from_program_root(program_root: &std::path::Path) -> Result<Self, NativeError> {
        if !program_root.is_absolute() { return Err(NativeError::Unavailable); }
        let root = program_root.canonicalize().map_err(|_| NativeError::Unavailable)?;
        let executable = root.join("runtime").join("file-worker").join("yichen-file-worker.exe");
        if !executable.is_file()
            || !executable.canonicalize().map_err(|_| NativeError::Unavailable)?.starts_with(&root) {
            return Err(NativeError::Unavailable);
        }
        Ok(Self::production(executable))
    }
}
#[derive(Clone, Debug)]
pub struct NativeWorkerSnapshot {
    pub process: ManagedProcessSnapshot,
    pub generation: Option<String>,
    pub active_reads: usize,
    pub active_write: bool,
    pub queued_reads: usize,
    pub queued_writes: usize,
    pub retained_objects: usize,
    pub host_io_threads: usize,
    pub host_supervisor_threads: usize,
}

pub struct NativeWorker {
    core: Arc<Core>,
}
/// Observes an already-created executor without keeping its client or owner
/// lease alive. Dropping the last client still requests the existing stop path.
#[derive(Clone)]
pub struct NativeWorkerLifecycle {
    core: Arc<Core>,
}
struct Core {
    config: FileWorkerConfig,
    source: String,
    started: Instant,
    state: Mutex<State>,
    changed: Condvar,
    next_request: AtomicU64,
    next_view: AtomicU64,
    desired_running: AtomicBool,
    restart_requested: AtomicBool,
    shutdown: AtomicBool,
    wake: mpsc::SyncSender<()>,
    threads: Arc<thread_ownership::Counts>,
    supervisor: Mutex<Option<std::thread::JoinHandle<()>>>,
}
struct State {
    process: ManagedProcessSnapshot,
    generation: Option<String>,
    connection: Option<Connection>,
    pending: BTreeMap<u64, Pending>,
    release: BTreeMap<u64, Cap>,
    execution: ExecutionStatus,
    lost: bool,
    ready: bool,
    heartbeat: Instant,
}
#[derive(Clone)]
struct Connection {
    generation: String,
    pid: u32,
    controls: mpsc::SyncSender<Header>,
    data: mpsc::SyncSender<Frame<Header>>,
    wake: mpsc::SyncSender<()>,
}
struct Pending {
    effect: bool,
    written: bool,
    effect_progress: Option<effect_progress::Watchdog>,
    root: String,
    view: Option<Arc<ViewInner>>,
    reply: mpsc::SyncSender<Result<Reply, NativeError>>,
}
struct UnstartedSupervisor(Option<Arc<Core>>);
impl Drop for UnstartedSupervisor {
    fn drop(&mut self) {
        if let Some(core) = self.0.take() {
            core.desired_running.store(false, Ordering::Release);
            let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
            state.process.desired = DesiredProcessState::Stopped;
            state.process.phase = ProcessPhase::Stopped;
            state.process.health = ProcessHealth::NotApplicable;
            core.changed.notify_all();
        }
    }
}
pub(crate) struct Reply {
    pub frame: Frame<Header>,
    core: Weak<Core>,
    orphan: Option<Cap>,
}
impl Reply {
    pub fn claim_opened(&mut self) {
        self.orphan = None;
    }
}
impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(cap) = &self.orphan {
            if let Some(core) = self.core.upgrade() {
                core.release(cap);
            }
        }
    }
}
#[derive(Clone)]
pub struct ReadView {
    inner: Arc<ViewInner>,
}
struct ViewInner {
    core: Weak<Core>,
    key: ViewKey,
    closed: AtomicBool,
}
impl ReadView {
    pub fn close(&self) {
        self.inner.close();
    }
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }
}
impl ViewInner {
    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            if let Some(core) = self.core.upgrade() {
                core.close_view(&self.key);
            }
        }
    }
}
impl Drop for ViewInner {
    fn drop(&mut self) {
        self.close();
    }
}

impl NativeWorker {
    pub fn launch(
        config: FileWorkerConfig,
        lease: Arc<NativeDomainOwnerLease>,
    ) -> Result<Arc<Self>, NativeError> {
        Self::launch_observed(config, lease, |_| Ok(()))
    }
    /// Register before any supervisor can spawn a child. Startup failure does
    /// not erase the observer or imply that an already-spawned child has exited.
    pub fn launch_observed(
        config: FileWorkerConfig,
        lease: Arc<NativeDomainOwnerLease>,
        observe: impl FnOnce(NativeWorkerLifecycle) -> Result<(), NativeError>,
    ) -> Result<Arc<Self>, NativeError> {
        if !config.executable.is_absolute()
            || !config.executable.is_file()
            || config.read_timeout.is_zero()
            || config.startup_timeout.is_zero()
            || config.startup_timeout > Duration::from_secs(30)
            || config.restart_policy.max_attempts > 8
            || config.restart_policy.max_backoff_ms > 60_000
            || RestartPolicy::limited(
                config.restart_policy.max_attempts,
                config.restart_policy.window_ms,
                config.restart_policy.initial_backoff_ms,
                config.restart_policy.max_backoff_ms,
            )
            .is_err()
        {
            return Err(NativeError::Unavailable);
        }
        let (wake, events) = mpsc::sync_channel(32);
        let process = ManagedProcessSnapshot {
            process_id: ManagedProcessId::new("native.local.files")
                .map_err(|_| NativeError::Unavailable)?,
            desired: DesiredProcessState::Running,
            phase: ProcessPhase::Starting,
            health: ProcessHealth::Pending,
            operating_system_pid: None,
            restart_attempts_in_window: 0,
            next_restart_at_ms: None,
            stop_reason: None,
            last_exit: None,
        };
        let core = Arc::new(Core {
            config,
            source: lease.binding_digest().to_owned(),
            started: Instant::now(),
            state: Mutex::new(State {
                process,
                generation: None,
                connection: None,
                pending: BTreeMap::new(),
                release: BTreeMap::new(),
                execution: ExecutionStatus::default(),
                lost: false,
                ready: false,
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
        let service = Arc::new(Self { core: core.clone() });
        let mut unstarted = UnstartedSupervisor(Some(core.clone()));
        observe(service.lifecycle())?;
        let ownership = thread_ownership::Ownership::acquire(&core, true)?;
        let supervisor_core = core.clone();
        let supervisor = std::thread::Builder::new()
            .name("file-native-supervisor".into())
            .spawn(move || {
                let _ownership = ownership;
                supervision::run(supervisor_core, lease, events);
            })
            .map_err(|_| NativeError::Unavailable)?;
        *core.supervisor.lock().unwrap_or_else(|p| p.into_inner()) = Some(supervisor);
        unstarted.0 = None;
        service.wait_running(service.core.config.startup_timeout)?;
        Ok(service)
    }
    pub fn snapshot(&self) -> NativeWorkerSnapshot {
        self.core.snapshot()
    }
    pub fn wait_running(&self, timeout: Duration) -> Result<(), NativeError> {
        let deadline = Instant::now() + timeout;
        let mut state = self.core.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if state.process.phase == ProcessPhase::Running && state.ready && !state.lost {
                return Ok(());
            }
            if state.process.phase == ProcessPhase::RestartExhausted
                || (state.process.phase == ProcessPhase::Stopped
                    && !self.core.desired_running.load(Ordering::Acquire)) {
                return Err(NativeError::Unavailable);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(NativeError::Unavailable);
            };
            state = self
                .core
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
    pub fn request_stop(&self) {
        self.core.request_stop();
    }
    pub fn request_restart(&self) {
        self.core.desired_running.store(true, Ordering::Release);
        self.core.restart_requested.store(true, Ordering::Release);
        let mut state = self.core.state.lock().unwrap_or_else(|p| p.into_inner());
        state.lost = true;
        drop(state);
        let _ = self.core.wake.try_send(());
    }
    pub fn wait_stopped(&self, timeout: Duration) -> bool {
        self.core.wait_stopped_until(Instant::now() + timeout)
    }
    pub fn lifecycle(&self) -> NativeWorkerLifecycle {
        NativeWorkerLifecycle { core: self.core.clone() }
    }
    pub fn open_view(&self) -> ReadView {
        ReadView {
            inner: Arc::new(ViewInner {
                core: Arc::downgrade(&self.core),
                key: ViewKey {
                    id: self.core.next_view.fetch_add(1, Ordering::Relaxed),
                    epoch: 1,
                },
                closed: AtomicBool::new(false),
            }),
        }
    }
    pub fn discover(&self) -> Result<Vec<ConnectedRoot>, NativeError> {
        self.discover_in_view(None)
    }
    pub fn discover_in_view(
        &self,
        view: Option<&ReadView>,
    ) -> Result<Vec<ConnectedRoot>, NativeError> {
        let response = self.call(Command::Discover, Vec::new(), view)?;
        match &response.frame.header {
            Header::Reply {
                result: Ok(Value::Roots { roots }),
                ..
            } => Ok(roots.iter().cloned().map(Into::into).collect()),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn logical_drives(&self, view: Option<&ReadView>) -> Result<Vec<LogicalDrive>, NativeError> {
        let response = self.call(Command::LogicalDrives, Vec::new(), view)?;
        match &response.frame.header {
            Header::Reply { result: Ok(Value::Drives { letters }), .. } if letters.len() <= 26 => {
                let mut drives = Vec::with_capacity(letters.len());
                for letter in letters {
                    let drive = LogicalDrive::new(*letter).map_err(|_| NativeError::Unavailable)?;
                    if drives.contains(&drive) { return Err(NativeError::Unavailable); }
                    drives.push(drive);
                }
                Ok(drives)
            }
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn resolve_drive(&self, drive: LogicalDrive, view: Option<&ReadView>) -> Result<ConnectedRoot, NativeError> {
        let response = self.call(Command::ResolveDrive { letter: drive.letter() }, Vec::new(), view)?;
        match &response.frame.header {
            Header::Reply { result: Ok(Value::ResolvedDrive { root }), .. } => Ok(root.clone().into()),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn open_connected(
        self: &Arc<Self>,
        root: &ConnectedRoot,
        expected: Option<WindowsIdentityScheme>,
        view: Option<&ReadView>,
    ) -> Result<RemoteDirectory, NativeError> {
        let response = self.call(
            Command::OpenRoot {
                root: Root::from(root),
                expected: expected.map(Into::into),
            },
            Vec::new(),
            view,
        )?;
        RemoteDirectory::from_response(self.clone(), response, view.cloned())
    }
    pub(crate) fn call(
        &self,
        command: Command,
        bytes: Vec<u8>,
        view: Option<&ReadView>,
    ) -> Result<Reply, NativeError> {
        #[cfg(feature = "read-diagnostics")]
        let observed_kind = crate::read_diagnostics::command_kind(&command);
        let result = pending::call(&self.core, command, bytes, view);
        #[cfg(feature = "read-diagnostics")]
        if result.is_ok() { crate::read_diagnostics::completed_command(observed_kind); }
        result
    }
    pub(crate) fn release(&self, cap: &Cap) {
        self.core.release(cap);
    }
    pub(crate) fn validate_directory_read_view(
        &self,
        cap: &Cap,
        previous: &ReadView,
        next: &ReadView,
    ) -> Result<(), NativeError> {
        let state = self.core.state.lock().map_err(|_| NativeError::Unavailable)?;
        let connection = state.connection.as_ref().ok_or(NativeError::Unavailable)?;
        let owner = Arc::downgrade(&self.core);
        // Rebinding only changes the read wrapper. It cannot reopen a stale
        // capability, create a new native object or revive a closed read view.
        if previous.is_closed() || next.is_closed()
            || !Weak::ptr_eq(&previous.inner.core, &owner)
            || !Weak::ptr_eq(&next.inner.core, &owner)
            || previous.inner.key.id == 0 || previous.inner.key.epoch == 0
            || next.inner.key.id == 0 || next.inner.key.epoch == 0
            || state.process.phase != ProcessPhase::Running || !state.ready || state.lost
            || !self.core.desired_running.load(Ordering::Acquire)
            || cap.kind != crate::protocol::Kind::Directory
            || !cap.validate(&connection.generation, &self.core.source)
            || state.release.contains_key(&cap.id)
        {
            return Err(NativeError::Unavailable);
        }
        Ok(())
    }
    #[cfg(feature = "worker-proof")]
    pub fn lifecycle_monitor(&self) -> NativeWorkerMonitor {
        NativeWorkerMonitor {
            core: self.core.clone(),
        }
    }
    #[cfg(feature = "worker-proof")]
    pub fn proof_arm_create_exit(
        &self,
        root: &ConnectedRoot,
        name: &str,
        delay_ms: u64,
    ) -> Result<(), NativeError> {
        self.call(
            Command::ProofArmCreateExit {
                root: Root::from(root),
                name: name.into(),
                delay_ms,
            },
            Vec::new(),
            None,
        )?;
        Ok(())
    }
}
impl Drop for NativeWorker {
    fn drop(&mut self) {
        self.core.shutdown.store(true, Ordering::Release);
        self.request_stop();
    }
}

impl NativeWorkerLifecycle {
    pub fn request_stop(&self) {
        self.core.request_stop();
    }
    pub fn actual_exit(&self) -> bool {
        let state = self.core.state.lock().unwrap_or_else(|p| p.into_inner());
        state.process.phase == ProcessPhase::Stopped
            && state.process.operating_system_pid.is_none()
    }
    pub fn wait_stopped_until(&self, deadline: Instant) -> bool {
        self.core.wait_stopped_until(deadline)
    }
    pub fn snapshot(&self) -> NativeWorkerSnapshot {
        self.core.snapshot()
    }
}

#[cfg(feature = "worker-proof")]
pub struct NativeWorkerMonitor {
    core: Arc<Core>,
}
#[cfg(feature = "worker-proof")]
impl NativeWorkerMonitor {
    pub fn snapshot(&self) -> NativeWorkerSnapshot {
        self.core.snapshot()
    }
    pub fn threads_finished(&self) -> bool {
        let mut handle = self
            .core
            .supervisor
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if handle
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            if let Some(handle) = handle.take() {
                let _ = handle.join();
            }
        }
        handle.is_none()
            && self.core.threads.io.load(Ordering::Acquire) == 0
            && self.core.threads.supervisor.load(Ordering::Acquire) == 0
    }
}

impl Core {
    fn request_stop(&self) {
        self.desired_running.store(false, Ordering::Release);
        let _ = self.wake.try_send(());
    }
    fn wait_stopped_until(&self, deadline: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if state.process.phase == ProcessPhase::Stopped
                && state.process.operating_system_pid.is_none()
            {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            state = self.changed.wait_timeout(state, remaining)
                .unwrap_or_else(|p| p.into_inner()).0;
        }
    }
    fn snapshot(&self) -> NativeWorkerSnapshot {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        NativeWorkerSnapshot {
            process: state.process.clone(),
            generation: state.generation.clone(),
            active_reads: state.execution.active_reads,
            active_write: state.execution.active_write.is_some(),
            queued_reads: state.execution.queued_reads,
            queued_writes: state.execution.queued_writes,
            retained_objects: state.execution.retained_objects,
            host_io_threads: self.threads.io.load(Ordering::Acquire),
            host_supervisor_threads: self.threads.supervisor.load(Ordering::Acquire),
        }
    }
    fn now(&self) -> u64 {
        self.started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }
    fn lost(&self, generation: &str) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.generation.as_deref() == Some(generation) {
            state.lost = true;
        }
        drop(state);
        let _ = self.wake.try_send(());
    }
    fn control(&self, header: Header) {
        let connection = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .connection
            .clone();
        if let Some(connection) = connection {
            if connection.controls.try_send(header).is_err() {
                self.lost(&connection.generation);
            }
            let _ = connection.wake.try_send(());
        }
    }
    fn release(&self, cap: &Cap) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.generation.as_deref() != Some(&cap.generation) || cap.source != self.source {
            return;
        }
        state.release.insert(cap.id, cap.clone());
        let connection = state.connection.clone();
        drop(state);
        if let Some(connection) = connection {
            let _ = connection.wake.try_send(());
        }
    }
    fn close_view(&self, view: &ViewKey) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let ids: Vec<_> = state
            .pending
            .iter()
            .filter(|(_, p)| !p.effect && p.view.as_ref().is_some_and(|v| &v.key == view))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(p) = state.pending.remove(&id) {
                let _ = p.reply.try_send(Err(NativeError::Unavailable));
            }
        }
        let generation = state.generation.clone();
        drop(state);
        if let Some(generation) = generation {
            self.control(Header::CloseView {
                generation,
                view: view.clone(),
            });
        }
    }
}

#[cfg(test)]
#[path = "../read_view_binding_tests.rs"]
mod read_view_binding_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_startup_registration_has_one_observer_and_no_child_or_threads() {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).unwrap();
        let key: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&key).unwrap());
        let mut observed = None;
        let mut registrations = 0;
        let result = NativeWorker::launch_observed(
            FileWorkerConfig::production(std::env::current_exe().unwrap()), lease,
            |lifecycle| {
                registrations += 1;
                observed = Some(lifecycle);
                Err(NativeError::Unavailable)
            },
        );
        assert!(matches!(result, Err(NativeError::Unavailable)));
        assert_eq!(registrations, 1);
        let lifecycle = observed.unwrap();
        assert!(lifecycle.actual_exit());
        let snapshot = lifecycle.snapshot();
        assert!(snapshot.process.operating_system_pid.is_none());
        assert_eq!(snapshot.host_io_threads, 0);
        assert_eq!(snapshot.host_supervisor_threads, 0);
        assert!(lifecycle.wait_stopped_until(Instant::now()));
    }
}
