//! Passive, bounded host observations of existing browse commands. No file
//! names, paths, selectors, operational references or bodies enter this ring.
use std::{collections::VecDeque, sync::{Arc, Mutex, OnceLock, Weak, atomic::{AtomicU64, Ordering}}};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use std::cell::Cell;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{LocalFileEntryView, LocalFileListPage, LocalFileQualificationOutcome, LocalFileViewDirectory, LocalFileViewLease};
use yichen_file_native::NativeError;
use yichen_local_files::{FileError, LocalFileManager};
use crate::{auth::{AuthenticatedInterconnectScope, DesktopIdentityState},
    local_file_runtime::{CapturedLocalFileDomain, DesktopLocalFilesState, captured_owner_domain}};
use super::error_code;

const CAPACITY: usize = 256;
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
static NEXT_EVENT: AtomicU64 = AtomicU64::new(1);
static RING: OnceLock<Mutex<VecDeque<ScopedEvent>>> = OnceLock::new();
static ORIGIN: OnceLock<Instant> = OnceLock::new();

#[derive(Clone, Serialize)]
struct Event {
    sequence: u64,
    request: u64,
    stage: &'static str,
    phase: &'static str,
    checkpoint: &'static str,
    monotonic_ms: u64,
    unix_time_ms: Option<u64>,
    request_elapsed_ms: u64,
    view_correlation: Option<String>,
    page_generation: Option<u64>,
    worker_generation: Option<String>,
    requested_rows: Option<usize>,
    continuation: bool,
    slot: Option<usize>,
    row_count: Option<usize>,
    denied_count: Option<usize>,
    list_present: Option<bool>,
    error_class: &'static str,
}
struct ScopedEvent { scope: String, manager: Option<Weak<LocalFileManager>>, event: Event }
pub(super) struct RequestTrace { scope: String, manager: Option<Weak<LocalFileManager>>, started: Instant,
    checkpoint: Cell<&'static str>, event: Event }
#[derive(Clone, Copy)]
pub(super) enum Stage { Enter, List, Qualify, Navigate, DisplayNavigate, Refresh, Parent }
impl Stage {
    fn name(self) -> &'static str { match self { Self::Enter => "enter", Self::List => "list", Self::Qualify => "qualify",
        Self::Navigate => "navigate", Self::DisplayNavigate => "display_navigate", Self::Refresh => "refresh", Self::Parent => "parent" } }
}

fn milliseconds(duration: std::time::Duration) -> u64 { duration.as_millis().min(u64::MAX as u128) as u64 }
fn in_domain(row: &ScopedEvent, scope: &str, manager: Option<&Weak<LocalFileManager>>) -> bool {
    row.scope == scope && match (&row.manager, manager) {
        (None, _) => true,
        (Some(row), Some(current)) => row.ptr_eq(current),
        (Some(_), None) => false,
    }
}

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts { hash.update((part.len() as u64).to_le_bytes()); hash.update(part.as_bytes()); }
    format!("{:x}", hash.finalize())
}
fn scope_key(scope: &AuthenticatedInterconnectScope) -> String {
    digest(&[&scope.epoch, &scope.native.owner_person_id, &scope.native.native_principal_id,
        &scope.native.device_id, &scope.native.personal_workspace_id, &scope.native.account_name, &scope.native.display_name, &scope.identity_public_key,
        &scope.device_public_key, scope.profile.workspace_database_key()])
}
fn push(ring: &mut VecDeque<ScopedEvent>, mut event: ScopedEvent) {
    event.event.sequence = NEXT_EVENT.fetch_add(1, Ordering::Relaxed);
    event.event.monotonic_ms = milliseconds(ORIGIN.get_or_init(Instant::now).elapsed());
    if ring.len() == CAPACITY { ring.pop_front(); }
    ring.push_back(event);
}
impl RequestTrace {
    fn record(&self, phase: &'static str, slot: Option<usize>, summary: Summary, error_class: &'static str) {
        let mut event = self.event.clone();
        event.phase = phase;
        event.slot = slot;
        event.row_count = summary.rows;
        event.denied_count = summary.denied;
        event.list_present = summary.list;
        event.error_class = error_class;
        event.checkpoint = self.checkpoint.get();
        event.unix_time_ms = SystemTime::now().duration_since(UNIX_EPOCH).ok().map(milliseconds);
        event.request_elapsed_ms = milliseconds(self.started.elapsed());
        event.worker_generation = self.manager.as_ref().and_then(Weak::upgrade).and_then(|manager|
            manager.native_worker_snapshot().and_then(|worker| worker.generation));
        if let Ok(mut ring) = RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(CAPACITY))).lock() {
            push(&mut ring, ScopedEvent { scope: self.scope.clone(), manager: self.manager.clone(), event });
        }
    }
    pub(super) fn checkpoint(&self, point: &'static str) {
        self.checkpoint.set(point);
        self.record("checkpoint", None, Summary::default(), "ok");
    }
    pub(super) fn child(&self, slot: usize, error: Option<NativeError>) {
        let class = match error {
            None => "ok", Some(NativeError::AccessDenied) => "access_denied",
            Some(NativeError::NotFound) => "not_found", Some(NativeError::VersionConflict) => "version_conflict",
            Some(NativeError::Conflict) => "conflict", Some(NativeError::InvalidName) => "invalid_name",
            Some(NativeError::Unavailable) => "unavailable", Some(NativeError::SourceUnsupported) => "source_unsupported",
            Some(NativeError::SourceUnavailable) => "source_unavailable", Some(NativeError::EffectUncertain) => "effect_uncertain",
            Some(NativeError::UnsafeObject) => "unsafe_object", Some(NativeError::UnsupportedIdentityProfile) => "unsupported_identity_profile",
            Some(NativeError::LimitExceeded) => "limit_exceeded",
        };
        self.record("child_metadata", Some(slot), Summary::default(), class);
    }
}

#[derive(Default)]
pub(super) struct Summary { rows: Option<usize>, denied: Option<usize>, list: Option<bool> }
impl Summary {
    pub(super) fn directory(value: &LocalFileViewDirectory) -> Self { Self::entry(&value.directory) }
    pub(super) fn entry(entry: &LocalFileEntryView) -> Self {
        Self { list: Some(entry.allowed_actions.contains(&yichen_contracts::ServerFileAction::List)), ..Self::default() }
    }
    pub(super) fn page(page: &LocalFileListPage) -> Self { Self { rows: Some(page.entries.len()), ..Self::default() } }
    pub(super) fn qualification(rows: &[LocalFileQualificationOutcome]) -> Self {
        Self { rows: Some(rows.len()), denied: Some(rows.iter().filter(|row|
            matches!(row, LocalFileQualificationOutcome::Denied { .. })).count()), list: None }
    }
}

pub(super) async fn with_browse_owner<T: Send + 'static>(app: AppHandle, stage: Stage,
    view: Option<LocalFileViewLease>, requested_rows: Option<usize>, continuation: bool,
    operation: impl FnOnce(&CapturedLocalFileDomain, u64, &RequestTrace) -> Result<T, FileError> + Send + 'static,
    summarize: impl FnOnce(&T) -> Summary + Send + 'static) -> Result<T, &'static str> {
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    tauri::async_runtime::spawn_blocking(move || {
        let mut trace = RequestTrace { scope: scope_key(&scope), manager: None, started,
            checkpoint: Cell::new("capture_domain"), event: Event {
            sequence: 0, request, stage: stage.name(), phase: "start", checkpoint: "capture_domain", monotonic_ms: 0, unix_time_ms: None, request_elapsed_ms: 0,
            view_correlation: view.as_ref().map(|view| digest(&[&scope.epoch, &view.view_ref])),
            page_generation: view.as_ref().map(|view| view.page_generation), worker_generation: None, requested_rows, continuation,
            slot: None, row_count: None, denied_count: None, list_present: None, error_class: "ok" } };
        trace.record("start", None, Summary::default(), "ok");
        let domain = captured_owner_domain(&app, &scope).map_err(|error| {
            let code = error_code(error);
            trace.record("result", None, Summary::default(), code);
            code
        })?;
        trace.manager = Some(Arc::downgrade(&domain.manager));
        trace.checkpoint.set("current_scope_before");
        domain.validate_current_scope().map_err(|error| {
            let code = error_code(error);
            trace.record("result", None, Summary::default(), code);
            code
        })?;
        trace.checkpoint("operation");
        let result = crate::ipc::unix_time_ms()
            .and_then(|now| operation(&domain, now.max(1), &trace).map_err(error_code))
            .and_then(|value| {
                trace.checkpoint.set("current_scope_after");
                domain.validate_current_scope().map_err(|error| if matches!(stage, Stage::Enter) {
                    "local_files.effect_uncertain"
                } else { error_code(error) })?;
                Ok(value)
            });
        match &result {
            Ok(value) => trace.record("result", None, summarize(value), "ok"),
            Err(code) => trace.record("result", None, Summary::default(), *code),
        }
        result
    }).await.map_err(|_| "local_files.worker_unavailable")?
}

/// Called only by the authenticated local native diagnostic adapter. Reading
/// never creates or restarts a file domain or worker, nor grants browse access.
pub(crate) async fn local_files_browse_diagnostics(app: AppHandle) -> Result<serde_json::Value, &'static str> {
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopLocalFilesState>();
        let key = scope_key(&scope);
        let Some(domain) = state.existing_for_scope(&app, &scope).map_err(error_code)? else {
            let events = match RING.get() {
                Some(ring) => ring.lock().map_err(|_| "local_files.unavailable")?.iter()
                    .filter(|row| in_domain(row, &key, None)).map(|row| row.event.clone()).collect::<Vec<_>>(),
                None => Vec::new(),
            };
            // Even capture failures are visible only to the same live identity.
            let current = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
                .ok_or("identity.authentication_required")?;
            if scope_key(&current) != key { return Err("local_files.denied"); }
            return Ok(serde_json::json!({ "capacity": CAPACITY, "domain_present": false,
                "history_complete": false, "retained_scope_events": events.len(),
                "oldest_sequence": events.first().map(|event| event.sequence),
                "newest_sequence": events.last().map(|event| event.sequence), "events": events }));
        };
        domain.validate_current_scope().map_err(error_code)?;
        let manager = Arc::downgrade(&domain.manager);
        let events = match RING.get() {
            Some(ring) => ring.lock().map_err(|_| "local_files.unavailable")?.iter()
                .filter(|row| in_domain(row, &key, Some(&manager)))
                .map(|row| row.event.clone()).collect::<Vec<_>>(),
            None => Vec::new(),
        };
        // Profile/session replacement after the read must not release metadata.
        state.existing_for_scope(&app, &scope).map_err(error_code)?
            .filter(|current| Arc::ptr_eq(&current.manager, &domain.manager)).ok_or("local_files.denied")?;
        domain.validate_current_scope().map_err(error_code)?;
        Ok(serde_json::json!({ "capacity": CAPACITY, "domain_present": true,
            "history_complete": false, "retained_scope_events": events.len(),
            "oldest_sequence": events.first().map(|event| event.sequence),
            "newest_sequence": events.last().map(|event| event.sequence), "events": events }))
    }).await.map_err(|_| "local_files.unavailable")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ring_is_bounded_and_wire_contains_only_fixed_metadata() {
        let mut ring = VecDeque::new();
        let trace = RequestTrace { scope: "internal-scope".into(), manager: None, started: Instant::now(),
            checkpoint: Cell::new("operation"), event: Event {
            sequence: 0, request: 0, stage: "qualify", phase: "result", checkpoint: "operation", monotonic_ms: 0, unix_time_ms: None,
            request_elapsed_ms: 0, view_correlation: None, page_generation: Some(1),
            worker_generation: None, requested_rows: Some(2), continuation: false, slot: None,
            row_count: Some(2), denied_count: Some(1), list_present: None, error_class: "ok" } };
        for request in 0..300 { let mut event = trace.event.clone(); event.request = request;
            push(&mut ring, ScopedEvent { scope: trace.scope.clone(), manager: None, event }); }
        assert_eq!(ring.len(), CAPACITY);
        assert_eq!(ring.front().unwrap().event.request, 44);
        assert!(ring.iter().zip(ring.iter().skip(1)).all(|(before, after)| before.event.sequence < after.event.sequence));
        assert!(ring.iter().zip(ring.iter().skip(1)).all(|(before, after)| before.event.monotonic_ms <= after.event.monotonic_ms));
        let wire = serde_json::to_value(&ring.back().unwrap().event).unwrap();
        assert_eq!(wire["denied_count"], 1);
        for field in ["scope", "path", "name", "selector", "entry_ref", "allowed_actions", "body"] {
            assert!(wire.get(field).is_none());
        }
    }
    #[test]
    fn capture_failures_are_scoped_without_reviving_another_domain() {
        let event = Event { sequence: 0, request: 1, stage: "refresh", phase: "result", checkpoint: "capture_domain",
            monotonic_ms: 1, unix_time_ms: Some(1), request_elapsed_ms: 0,
            view_correlation: None, page_generation: None, worker_generation: None, requested_rows: None,
            continuation: false, slot: None, row_count: None, denied_count: None, list_present: None, error_class: "local_files.denied" };
        let pending = ScopedEvent { scope: "owner-a".into(), manager: None, event: event.clone() };
        assert!(in_domain(&pending, "owner-a", None));
        assert!(!in_domain(&pending, "owner-b", None));
        let other = ScopedEvent { scope: "owner-a".into(), manager: Some(Weak::new()), event };
        assert!(!in_domain(&other, "owner-a", None));
        assert_eq!(milliseconds(std::time::Duration::from_secs(20 * 60)), 1_200_000);
    }
}
