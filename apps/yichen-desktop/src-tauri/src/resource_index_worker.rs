//! A private owner pipe to the installed database worker, not a model runtime.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_file_native::{NativeDirectory, NativeError};
use yichen_process_native::KillOnCloseJob;
use yichen_resource::PostgresResourceIdentityStore;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::resource_index_sources::ResourceIndexSources;
use crate::resource_manager::{DesktopResourceManagerState, ResourceManagerEpochFence};

use super::{
    DesktopResourceIndexState, INVALID_REQUEST, OWNER_UNAVAILABLE, WORKER_UNAVAILABLE,
    require_owner,
};

#[path = "resource_index_ocr.rs"]
mod ocr;
use ocr::OcrAuthority;
#[path = "resource_index_slice_tasks.rs"]
mod slice_tasks;
use slice_tasks::SliceTaskAuthority;

const PIPE_BUSY: &str = "resource.index_workspace.busy";
const PIPE_PROTOCOL: &str = "resource.index_workspace.worker_protocol_invalid";
const PIPE_UNCONFIRMED: &str = "resource.index_workspace.response_unconfirmed";
const STORE_ADMISSION_BUSY: &str = "resource.database_index.admission_busy";
const FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING: usize = 8;
const MAX_CALLBACKS: usize = 4;
const MAX_OUTBOUND: usize = MAX_PENDING + MAX_CALLBACKS + 1;
const STARTUP_WAIT: Duration = Duration::from_secs(12);

type Reply = Result<Value, String>;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum FromWorker {
    Ready {},
    Result {
        id: u64,
        ok: bool,
        #[serde(default)]
        result: Value,
        code: Option<String>,
    },
    Host {
        id: u64,
        operation: String,
        args: Value,
    },
}

struct OwnedChild {
    child: Child,
    job: Option<KillOnCloseJob>,
}

impl OwnedChild {
    fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            let _ = job.terminate_and_wait(Duration::from_secs(2));
        }
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.try_wait();
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) struct DatabaseWorker {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    generation: u64,
    fence: ResourceManagerEpochFence,
    identities: Arc<PostgresResourceIdentityStore>,
    root: PathBuf,
    sources: ResourceIndexSources,
    ocr: OcrAuthority,
    slice_tasks: SliceTaskAuthority,
    live: AtomicBool,
    child: Mutex<OwnedChild>,
    outbound: SyncSender<Value>,
    sequence: AtomicU64,
    pending: Mutex<HashMap<u64, SyncSender<Reply>>>,
    host_active: Mutex<BTreeMap<u64, ()>>,
    callbacks: AtomicUsize,
}

impl DatabaseWorker {
    pub(super) fn start(
        app: &AppHandle,
        scope: AuthenticatedInterconnectScope,
        generation: u64,
        admission_backoff: &[Duration],
    ) -> Result<Arc<Self>, &'static str> {
        require_owner(app, &scope)?;
        if !app
            .state::<DesktopResourceIndexState>()
            .permits_generation(generation)
        {
            return Err(WORKER_UNAVAILABLE);
        }
        let person = &scope.native.owner_person_id;
        let manager = app.state::<DesktopResourceManagerState>();
        let workspace = manager.authenticated_resource_workspace_id(person)?;
        if workspace != scope.native.personal_workspace_id {
            return Err(OWNER_UNAVAILABLE);
        }
        let fence = manager
            .capture_epoch_fence(person.clone())
            .map_err(|_| OWNER_UNAVAILABLE)?;
        let require_start_scope = || {
            require_owner(app, &scope)?;
            if !app
                .state::<DesktopResourceIndexState>()
                .permits_generation(generation)
            {
                return Err(WORKER_UNAVAILABLE);
            }
            manager
                .ensure_epoch_fence(&fence)
                .map_err(|_| OWNER_UNAVAILABLE)
        };
        let identities = wait_for_store_admission(admission_backoff, || {
            require_start_scope()?;
            crate::authenticated_resource_store_if_ready(app, person)
        })?;
        require_start_scope()?;
        let profile_root = scope.profile.paths().personal_workspace_directory();
        let owner_directory = NativeDirectory::open_trusted(profile_root)
            .map_err(|_| "resource.index_workspace.storage_unavailable")?;
        let data_name = "database-index";
        let directory = open_or_create_directory(&owner_directory, data_name)?;
        open_or_create_directory(&directory, "runtime-temp")?;
        let root = profile_root.join(data_name);
        let runtime = app.state::<DesktopLlmWorkbenchState>().runtime_root();
        let program = "llm-workbench-sidecar.exe";
        let runtime_anchor =
            NativeDirectory::open_trusted(&runtime).map_err(|_| WORKER_UNAVAILABLE)?;
        let _executable = runtime_anchor
            .open_file(OsStr::new(program), false)
            .map_err(|_| WORKER_UNAVAILABLE)?;
        let _library = runtime_anchor
            .open_directory(OsStr::new("_internal"))
            .map_err(|_| WORKER_UNAVAILABLE)?;
        require_start_scope()?;

        let mut command = Command::new(runtime.join(program));
        command
            .arg("--resource-database-worker-stdio")
            .current_dir(&runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear()
            .env("TEMP", root.join("runtime-temp"))
            .env("TMP", root.join("runtime-temp"))
            .env("PYTHONUTF8", "1");
        for key in [
            "SystemRoot",
            "WINDIR",
            "ProgramFiles",
            "ProgramW6432",
            "ProgramFiles(x86)",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = OwnedChild {
            child: command.spawn().map_err(|_| WORKER_UNAVAILABLE)?,
            job: None,
        };
        child.job = Some(KillOnCloseJob::assign(&child.child).map_err(|_| WORKER_UNAVAILABLE)?);
        let stdin = child.child.stdin.take().ok_or(WORKER_UNAVAILABLE)?;
        let stdout = child.child.stdout.take().ok_or(WORKER_UNAVAILABLE)?;
        let (outbound, output) = mpsc::sync_channel::<Value>(MAX_OUTBOUND);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = Arc::new(Self {
            app: app.clone(),
            scope,
            generation,
            fence,
            identities,
            root,
            sources: ResourceIndexSources::default(),
            ocr: OcrAuthority::default(),
            slice_tasks: SliceTaskAuthority::default(),
            live: AtomicBool::new(true),
            child: Mutex::new(child),
            outbound,
            sequence: AtomicU64::new(1),
            pending: Mutex::default(),
            callbacks: AtomicUsize::new(0),
            host_active: Mutex::default(),
        });
        let end = Arc::downgrade(&worker);
        std::thread::Builder::new()
            .name("resource-index-output".into())
            .spawn(move || {
                let mut stdin = stdin;
                while let Ok(message) = output.recv() {
                    if serde_json::to_writer(&mut stdin, &message).is_err()
                        || stdin.write_all(b"\n").and_then(|_| stdin.flush()).is_err()
                    {
                        if let Some(active) = end.upgrade() {
                            active.stop();
                        }
                        break;
                    }
                    if end.upgrade().is_none_or(|active| !active.is_live()) {
                        break;
                    }
                }
            })
            .map_err(|_| WORKER_UNAVAILABLE)?;
        let end = Arc::downgrade(&worker);
        std::thread::Builder::new()
            .name("resource-index-input".into())
            .spawn(move || {
                Self::read_frames(BufReader::new(stdout), end, ready_tx);
            })
            .map_err(|_| WORKER_UNAVAILABLE)?;
        worker.require_current()?;
        worker.send(json!({"type":"init", "root": &worker.root}))?;
        if ready_rx.recv_timeout(STARTUP_WAIT).is_err() || !worker.is_live() {
            worker.stop();
            return Err(WORKER_UNAVAILABLE);
        }
        if let Err(code) = worker.require_current() {
            worker.stop();
            return Err(code);
        }
        Ok(worker)
    }

    pub(super) fn matches(&self, scope: &AuthenticatedInterconnectScope) -> bool {
        self.scope.epoch == scope.epoch && self.scope.native == scope.native
    }

    pub(super) fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }

    pub(super) fn stop(&self) {
        if !self.live.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut child) = self.child.lock() {
            child.stop();
        }
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }

    pub(super) fn require_current(&self) -> Result<(), &'static str> {
        if !self.is_live()
            || !self
                .app
                .state::<DesktopResourceIndexState>()
                .permits_generation(self.generation)
        {
            return Err(WORKER_UNAVAILABLE);
        }
        require_owner(&self.app, &self.scope)?;
        self.app
            .state::<DesktopResourceManagerState>()
            .ensure_epoch_fence(&self.fence)
            .map_err(|_| OWNER_UNAVAILABLE)
    }

    fn send(&self, message: Value) -> Result<(), &'static str> {
        if !self.is_live() {
            return Err(WORKER_UNAVAILABLE);
        }
        self.outbound
            .try_send(message)
            .map_err(|error| match error {
                TrySendError::Full(_) => PIPE_BUSY,
                TrySendError::Disconnected(_) => WORKER_UNAVAILABLE,
            })
    }

    pub(super) fn command(&self, name: &str, args: Value, mutation: bool, wait: Duration) -> Reply {
        self.require_current()?;
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let message = json!({"type":"command", "id":id, "command":name, "args":args});
        if serde_json::to_vec(&message)
            .map_err(|_| INVALID_REQUEST)?
            .len()
            >= FRAME_BYTES
        {
            return Err(INVALID_REQUEST.into());
        }
        let (send, receive) = mpsc::sync_channel(1);
        {
            let mut pending = self.pending.lock().map_err(|_| WORKER_UNAVAILABLE)?;
            if pending.len() >= MAX_PENDING {
                return Err(PIPE_BUSY.into());
            }
            pending.insert(id, send);
            if let Err(error) = self.send(message) {
                pending.remove(&id);
                return Err(error.into());
            }
        }
        let response = receive.recv_timeout(wait);
        if response.is_err() {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return Err(if mutation {
                PIPE_UNCONFIRMED
            } else {
                WORKER_UNAVAILABLE
            }
            .into());
        }
        self.require_current()
            .map_err(|code| if mutation { PIPE_UNCONFIRMED } else { code })?;
        response.map_err(|_| PIPE_PROTOCOL)?
    }

    fn read_frames(mut reader: impl BufRead, worker: Weak<Self>, ready: SyncSender<()>) {
        let mut started = false;
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            let Ok(size) = reader
                .by_ref()
                .take((FRAME_BYTES + 1) as u64)
                .read_until(b'\n', &mut bytes)
            else {
                break;
            };
            if size == 0 || size > FRAME_BYTES || bytes.last() != Some(&b'\n') {
                break;
            }
            let Ok(frame) = serde_json::from_slice::<FromWorker>(&bytes) else {
                break;
            };
            let Some(active) = worker.upgrade().filter(|active| active.is_live()) else {
                break;
            };
            match frame {
                FromWorker::Ready {} if !started => {
                    started = true;
                    if ready.send(()).is_err() {
                        break;
                    }
                }
                FromWorker::Result {
                    id,
                    ok,
                    result,
                    code,
                } if started => {
                    let reply = match (ok, code) {
                        (true, None) => Ok(result),
                        (false, Some(code)) if result.is_null() => Err(safe_code(&code)),
                        _ => break,
                    };
                    if let Ok(mut pending) = active.pending.lock()
                        && let Some(send) = pending.remove(&id)
                    {
                        let _ = send.try_send(reply);
                    }
                }
                FromWorker::Host {
                    id,
                    operation,
                    args,
                } if started && args.is_object() => {
                    if !active.begin_callback(id, operation, args) {
                        break;
                    }
                }
                _ => break,
            }
        }
        if let Some(active) = worker.upgrade() {
            active.stop();
        }
    }

    fn begin_callback(self: &Arc<Self>, id: u64, operation: String, args: Value) -> bool {
        if id == 0 || !matches_host_route(&operation) {
            return self
                .send(host_reply(id, Err(INVALID_REQUEST.into())))
                .is_ok();
        }
        let Ok(mut running) = self.host_active.lock() else {
            return false;
        };
        if running.contains_key(&id) {
            return false;
        }
        if self.callbacks.fetch_add(1, Ordering::AcqRel) >= MAX_CALLBACKS {
            self.callbacks.fetch_sub(1, Ordering::AcqRel);
            return self.send(host_reply(id, Err(PIPE_BUSY.into()))).is_ok();
        }
        running.insert(id, ());
        drop(running);
        let worker = Arc::clone(self);
        std::thread::Builder::new()
            .name("resource-index-callback".into())
            .spawn(move || {
                let result = worker.dispatch_host(&operation, args);
                if let Ok(mut running) = worker.host_active.lock() {
                    running.remove(&id);
                }
                worker.callbacks.fetch_sub(1, Ordering::AcqRel);
                let response = host_reply(id, result);
                if serde_json::to_vec(&response).is_ok_and(|bytes| bytes.len() < FRAME_BYTES)
                    && worker.send(response).is_ok()
                {
                    return;
                }
                worker.stop();
            })
            .is_ok()
    }

    fn dispatch_host(self: &Arc<Self>, operation: &str, args: Value) -> Reply {
        self.require_current()?;
        let result = match operation {
            "runtime_instance_ref" if args.as_object().is_some_and(serde_json::Map::is_empty) => {
                let trace = crate::ipc::fresh_trace()?;
                let session = self
                    .app
                    .state::<DesktopLlmWorkbenchState>()
                    .runtime_bridge()
                    .capture_native_session(&self.scope, &trace)
                    .map_err(|error| safe_code(&error.code))?;
                Ok(json!({"runtime_instance_ref": session.runtime_instance_ref()}))
            }
            "ocr_task" => self.ocr.request(&self.app, &self.scope, &self.root, args),
            "database_ocr_route" if args.as_object().is_some_and(serde_json::Map::is_empty) => {
                Ok(json!({"enabled":ocr::local_ocr_enabled(&self.app, &self.scope)?}))
            }
            "database_slice_require" if args.as_object().is_some_and(serde_json::Map::is_empty) => {
                self.slice_tasks.require_submit(self).map_err(str::to_owned)
            }
            "database_slice_task" => self.slice_tasks.request(self, args).map_err(str::to_owned),
            "database_slice_tool_status" => {
                self.slice_tasks.observe(self, args).map_err(str::to_owned)
            }
            "catalog"
            | "inspect_source"
            | "stage_source_begin"
            | "stage_source_poll"
            | "publish_index"
            | "read_publication"
            | "publication_head"
            | "read_publication_image" => {
                let identity = self.app.state::<DesktopIdentityState>();
                self.sources
                    .dispatch_guarded(
                        &self.identities,
                        &self.scope.native.owner_person_id,
                        &self.root,
                        operation,
                        args,
                        &|| self.require_current(),
                        || {
                            self.require_current()?;
                            identity.enter_interconnect_commit(&self.scope)
                        },
                    )
                    .map_err(str::to_owned)
            }
            _ => Err(INVALID_REQUEST.into()),
        };
        self.require_current()?;
        result
    }
}

fn wait_for_store_admission<T>(
    backoff: &[Duration],
    mut observe: impl FnMut() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    // Contention is pre-admission: no process, command, or task is retried.
    let mut result = observe();
    for &delay in backoff {
        if !matches!(result, Err(STORE_ADMISSION_BUSY)) {
            break;
        }
        std::thread::sleep(delay);
        result = observe();
    }
    result
}

fn open_or_create_directory(
    parent: &NativeDirectory,
    name: &str,
) -> Result<NativeDirectory, &'static str> {
    match parent.open_directory(OsStr::new(name)) {
        Ok(directory) => Ok(directory),
        Err(NativeError::NotFound) => parent
            .create_directory(name)
            .map_err(|_| "resource.index_workspace.storage_unavailable"),
        Err(_) => Err("resource.index_workspace.storage_unavailable"),
    }
}

fn matches_host_route(operation: &str) -> bool {
    matches!(
        operation,
        "runtime_instance_ref"
            | "ocr_task"
            | "database_ocr_route"
            | "database_slice_task"
            | "database_slice_require"
            | "database_slice_tool_status"
            | "catalog"
            | "inspect_source"
            | "stage_source_begin"
            | "stage_source_poll"
            | "publish_index"
            | "read_publication"
            | "publication_head"
            | "read_publication_image"
    )
}

fn host_reply(id: u64, result: Reply) -> Value {
    match result {
        Ok(value) => json!({"type":"result", "id":id, "ok":true, "result":value}),
        Err(code) => json!({"type":"result", "id":id, "ok":false, "code":safe_code(&code)}),
    }
}

pub(super) fn safe_code(code: &str) -> String {
    if (4..=160).contains(&code.len())
        && code.contains('.')
        && code.bytes().all(|value| {
            value.is_ascii_lowercase()
                || value.is_ascii_digit()
                || matches!(value, b'.' | b'_' | b'-')
        })
    {
        return code.to_owned();
    }
    PIPE_PROTOCOL.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_store_connect_recovers_from_contended_postgres_gate() {
        let operation = Mutex::new(crate::AuthenticatedPostgresOperationState::default());
        let mut held = Some(operation.lock().unwrap());
        held.as_mut()
            .unwrap()
            .record_ready("workspace-a".to_owned());
        let mut attempts = 0;
        let result = wait_for_store_admission(&[Duration::ZERO; 2], || {
            attempts += 1;
            let result = crate::observe_authenticated_postgres_readiness(
                &operation,
                "workspace-a",
                || Ok(7),
            );
            if held.take().is_some() {
                assert_eq!(result, Err(STORE_ADMISSION_BUSY));
            }
            result
        });
        assert_eq!(result, Ok(7));
        assert_eq!(attempts, 2);
    }

    #[test]
    fn index_store_connect_preserves_revocation_and_has_a_finite_busy_budget() {
        let mut attempts = 0;
        let result = wait_for_store_admission(&[Duration::ZERO; 2], || -> Result<(), _> {
            attempts += 1;
            if attempts == 1 {
                return Err(STORE_ADMISSION_BUSY);
            }
            Err(OWNER_UNAVAILABLE)
        });
        assert_eq!(result, Err(OWNER_UNAVAILABLE));
        assert_eq!(attempts, 2);

        let mut attempts = 0;
        let result = wait_for_store_admission(&[Duration::ZERO; 2], || -> Result<(), _> {
            attempts += 1;
            Err(STORE_ADMISSION_BUSY)
        });
        assert_eq!(result, Err(STORE_ADMISSION_BUSY));
        assert_eq!(attempts, 3);
    }

    #[test]
    fn pipe_excludes_unreviewed_operations_and_diagnostics() {
        assert!(matches_host_route("read_publication_image"));
        assert!(matches_host_route("database_ocr_route"));
        assert!(!matches_host_route("database_ocr_declaration"));
        assert!(!matches_host_route("database_slice_tool"));
        assert!(!matches_host_route("read_file"));
        assert!(!matches_host_route("llm.task.submit"));
        assert_eq!(
            safe_code("llm.workbench.not_ready"),
            "llm.workbench.not_ready"
        );
        assert_eq!(safe_code("I:/private/data"), PIPE_PROTOCOL);
    }

    #[test]
    fn worker_frames_cannot_add_owner_or_reply_fields() {
        assert!(serde_json::from_value::<FromWorker>(json!({"type":"ready"})).is_ok());
        assert!(
            serde_json::from_value::<FromWorker>(json!({"type":"ready","owner":"someone"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<FromWorker>(
                json!({"type":"result","id":1,"ok":true,"result":null})
            )
            .is_ok()
        );
        assert!(
            serde_json::from_value::<FromWorker>(
                json!({"type":"result","id":1,"ok":true,"result":null,"owner":"someone"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<FromWorker>(
                json!({"type":"host","id":1,"operation":"catalog","args":{},"scope":"foreign"})
            )
            .is_err()
        );
    }
}
