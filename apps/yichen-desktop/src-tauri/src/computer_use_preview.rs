//! Main-renderer presentation of already-confirmed Computer Use captures.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use tauri::{AppHandle, Emitter as _, Manager as _, Webview, ipc::Response};
use tokio::sync::Notify;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, TraceContext};
use yichen_managed_sidecar::ManagedSidecarRuntimeWitness;

use crate::{
    DesktopIdentityState, DesktopModeState, DesktopWorkspaceState,
    auth::AuthenticatedInterconnectScope, beichen::DesktopBeichenState,
    conversation_workbench::{LocalSessionPin, identity_payload}, llm_workbench::DesktopLlmWorkbenchState,
};

const LIST: &str = "computer_use.preview.list";
const READ: &str = "computer_use.preview.read";
const UNAVAILABLE: &str = "computer_use.preview_unavailable";
const EVENT: &str = "computer-use-preview:changed";
const PREVIEW_TTL: Duration = Duration::from_secs(120);
const MAX_RECEIPTS: usize = 128;
const MAX_IMAGE_BYTES: usize = 12 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 24 * 1024 * 1024;
const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";

#[derive(Clone, PartialEq, Eq)]
struct Owner {
    person: String,
    principal: String,
    workspace: String,
    identity_epoch: String,
}

impl From<&AuthenticatedInterconnectScope> for Owner {
    fn from(identity: &AuthenticatedInterconnectScope) -> Self {
        Self {
            person: identity.native.owner_person_id.clone(),
            principal: identity.native.native_principal_id.clone(),
            workspace: identity.native.personal_workspace_id.clone(),
            identity_epoch: identity.epoch.clone(),
        }
    }
}

#[derive(Deserialize, Clone, PartialEq, Eq)]
#[serde(tag = "host", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ComputerUsePreviewScope {
    Beichen {
        workspace_id: String,
        session_id: String,
    },
    Workbench {
        project_id: String,
        conversation_id: String,
        owner_epoch: u64,
    },
}

fn is_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_identifier(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

impl ComputerUsePreviewScope {
    fn valid_for(&self, owner: &Owner) -> bool {
        match self {
            Self::Beichen {
                workspace_id,
                session_id,
            } => workspace_id == &owner.workspace && is_identifier(session_id),
            Self::Workbench {
                project_id,
                conversation_id,
                owner_epoch,
            } => {
                is_id(project_id)
                    && is_id(conversation_id)
                    && (1..=((1_u64 << 53) - 1)).contains(owner_epoch)
            }
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(tag = "host", rename_all = "snake_case")]
pub(crate) enum ComputerUsePreviewRow {
    Beichen {
        request_id: String,
    },
    Workbench {
        turn_id: String,
        turn_epoch: String,
        attempt_id: String,
    },
}

impl ComputerUsePreviewRow {
    fn valid_for(&self, scope: &ComputerUsePreviewScope) -> bool {
        match (self, scope) {
            (Self::Beichen { request_id }, ComputerUsePreviewScope::Beichen { .. }) => {
                is_identifier(request_id)
            }
            (
                Self::Workbench {
                    turn_id,
                    turn_epoch,
                    attempt_id,
                },
                ComputerUsePreviewScope::Workbench { .. },
            ) => [turn_id, turn_epoch, attempt_id]
                .into_iter()
                .all(|id| is_id(id)),
            _ => false,
        }
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct PreviewReceipt {
    #[serde(flatten)]
    row: ComputerUsePreviewRow,
    preview_ref: String,
    captured_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    available: bool,
}

struct LiveImage {
    png: Vec<u8>,
    worker_current: Box<dyn Fn() -> bool + Send + Sync>,
    retired: Arc<Notify>,
}

impl Drop for LiveImage {
    fn drop(&mut self) {
        self.retired.notify_one();
    }
}

struct Entry {
    owner: Owner,
    scope: ComputerUsePreviewScope,
    receipt: PreviewReceipt,
    expires: Instant,
    image: Option<LiveImage>,
}

impl Entry {
    fn matches(&self, owner: &Owner, scope: &ComputerUsePreviewScope) -> bool {
        &self.owner == owner && &self.scope == scope
    }

    fn forget_image(&mut self) -> bool {
        self.receipt.available = false;
        self.image.take().is_some()
    }
}

#[derive(Default)]
struct Receipts {
    entries: VecDeque<Entry>,
}

impl Receipts {
    fn trim(&mut self, now: Instant) {
        for entry in &mut self.entries {
            if entry.expires <= now
                || entry
                    .image
                    .as_ref()
                    .is_some_and(|image| !(image.worker_current)())
            {
                entry.forget_image();
            }
        }
    }

    fn record(&mut self, entry: Entry, now: Instant) {
        self.trim(now);
        self.entries.push_back(entry);
        if self.entries.len() > MAX_RECEIPTS {
            self.entries.pop_front();
        }
        let mut bytes = self
            .entries
            .iter()
            .filter_map(|entry| entry.image.as_ref())
            .map(|image| image.png.len())
            .sum::<usize>();
        for entry in &mut self.entries {
            if bytes <= MAX_CACHE_BYTES {
                break;
            }
            if let Some(image) = &entry.image {
                bytes -= image.png.len();
                entry.forget_image();
            }
        }
    }

    fn list(
        &mut self,
        owner: &Owner,
        scope: &ComputerUsePreviewScope,
        now: Instant,
    ) -> Vec<PreviewReceipt> {
        self.trim(now);
        self.entries
            .iter()
            .filter(|entry| entry.matches(owner, scope))
            .map(|entry| entry.receipt.clone())
            .collect()
    }

    fn read(
        &mut self,
        owner: &Owner,
        scope: &ComputerUsePreviewScope,
        preview_ref: &str,
        now: Instant,
    ) -> Option<Vec<u8>> {
        self.trim(now);
        self.entries
            .iter()
            .find(|entry| entry.matches(owner, scope) && entry.receipt.preview_ref == preview_ref)
            .and_then(|entry| entry.image.as_ref())
            .map(|image| image.png.clone())
    }
}

#[derive(Default)]
pub(crate) struct DesktopComputerUsePreviewState(Mutex<Receipts>);

/// This never changes the underlying tool result or stores a file. Pixels are
/// forgotten on the first of eviction, worker retirement, or expiry.
pub(crate) fn record(
    app: &AppHandle,
    identity: &AuthenticatedInterconnectScope,
    worker: &ManagedSidecarRuntimeWitness,
    scope: ComputerUsePreviewScope,
    row: ComputerUsePreviewRow,
    captured_at_unix_ms: u64,
    png: Vec<u8>,
) {
    let owner = Owner::from(identity);
    if !scope.valid_for(&owner)
        || !row.valid_for(&scope)
        || !worker.is_current()
        || captured_at_unix_ms == 0
        || png.len() < 33
        || !png.starts_with(PNG_HEADER)
    {
        return;
    }
    let Some(state) = app.try_state::<DesktopComputerUsePreviewState>() else {
        return;
    };
    let Ok(preview_ref) = crate::ipc::random_hex(16) else {
        return;
    };
    let Ok(now_unix_ms) = crate::ipc::unix_time_ms() else {
        return;
    };
    let now = Instant::now();
    let expires_at_unix_ms = captured_at_unix_ms.saturating_add(PREVIEW_TTL.as_millis() as u64);
    let remaining =
        Duration::from_millis(expires_at_unix_ms.saturating_sub(now_unix_ms)).min(PREVIEW_TTL);
    let expires = now + remaining;
    let retired = Arc::new(Notify::new());
    let image = (!remaining.is_zero() && png.len() <= MAX_IMAGE_BYTES).then(|| {
        let worker = worker.clone();
        LiveImage {
            png,
            worker_current: Box::new(move || worker.is_current()),
            retired: Arc::clone(&retired),
        }
    });
    let available = image.is_some();
    if let Ok(mut cache) = state.0.lock() {
        cache.record(
            Entry {
                owner,
                scope,
                expires,
                image,
                receipt: PreviewReceipt {
                    row,
                    preview_ref: preview_ref.clone(),
                    captured_at_unix_ms,
                    expires_at_unix_ms,
                    available,
                },
            },
            now,
        );
    } else {
        return;
    }
    if available {
        let wake = Arc::clone(&retired);
        let invalidation = worker.subscribe_invalidation(move || wake.notify_one());
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _invalidation = invalidation;
            let _ = tokio::time::timeout_at(expires.into(), retired.notified()).await;
            let state = app.state::<DesktopComputerUsePreviewState>();
            let removed = state
                .0
                .lock()
                .ok()
                .and_then(|mut cache| {
                    cache
                        .entries
                        .iter_mut()
                        .find(|entry| entry.receipt.preview_ref == preview_ref)
                        .map(Entry::forget_image)
                })
                .unwrap_or(false);
            if removed {
                let _ = app.emit_to("main", EVENT, ());
            }
        });
    }
    let _ = app.emit_to("main", EVENT, ());
}

fn validate_request<T>(
    webview: &Webview,
    request: &CommandEnvelope<T>,
    operation: &str,
) -> Result<(), &'static str> {
    if !crate::ipc_caller::is_main_renderer(webview)
        || request.command != operation
        || request.idempotency.is_some()
    {
        return Err(UNAVAILABLE);
    }
    request.validate().map_err(|_| UNAVAILABLE)
}

fn check_local(
    app: &AppHandle,
    identity: &AuthenticatedInterconnectScope,
) -> Result<(), &'static str> {
    let workspace = &identity.native.personal_workspace_id;
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(identity)
        .map_err(|_| UNAVAILABLE)?;
    crate::ensure_personal_beichen_available(&app.state::<DesktopModeState>())
        .map_err(|_| UNAVAILABLE)?;
    app.state::<DesktopWorkspaceState>()
        .resolve_page(workspace, workspace)
        .map_err(|_| UNAVAILABLE)?;
    Ok(())
}

fn local_owner(
    app: &AppHandle,
    scope: &ComputerUsePreviewScope,
) -> Result<(AuthenticatedInterconnectScope, Owner), &'static str> {
    let identity = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    let owner = Owner::from(&identity);
    if !scope.valid_for(&owner) {
        return Err(UNAVAILABLE);
    }
    check_local(app, &identity)?;
    Ok((identity, owner))
}

fn check_session(
    app: &AppHandle,
    identity: &AuthenticatedInterconnectScope,
    scope: &ComputerUsePreviewScope,
    design: bool,
    trace: TraceContext,
) -> Result<(), &'static str> {
    let person = &identity.native.owner_person_id;
    match scope {
        ComputerUsePreviewScope::Beichen {
            workspace_id,
            session_id,
        } => {
            if design {
                return Err(UNAVAILABLE);
            }
            // This existing check only admits the native session, not an attachment.
            app.state::<DesktopBeichenState>()
                .validate_native_attachment_session(person, workspace_id, session_id, trace)
                .map_err(|_| UNAVAILABLE)?;
        }
        ComputerUsePreviewScope::Workbench {
            project_id,
            conversation_id,
            owner_epoch,
        } => {
            let pin = LocalSessionPin {
                workspace: &identity.native.personal_workspace_id,
                project: project_id,
                conversation: conversation_id,
                owner_epoch: *owner_epoch,
                design,
            };
            let (operation, target) = pin.lookup();
            let workbench = app.state::<DesktopLlmWorkbenchState>();
            let payload = identity_payload(identity, operation, target);
            let reply = workbench
                .native_conversation_request(person, trace, payload)
                .map_err(|_| UNAVAILABLE)?;
            pin.verified(&reply).ok_or(UNAVAILABLE)?;
        }
    }
    check_local(app, identity)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListRequest {
    scope: ComputerUsePreviewScope,
    #[serde(default)]
    design: bool,
}

#[tauri::command]
pub(crate) async fn computer_use_preview_list(
    app: AppHandle,
    webview: Webview,
    request: CommandEnvelope<ListRequest>,
) -> Result<CommandResponseEnvelope<Vec<PreviewReceipt>>, &'static str> {
    validate_request(&webview, &request, LIST)?;
    tauri::async_runtime::spawn_blocking(move || {
        let CommandEnvelope {
            payload: ListRequest { scope, design },
            trace,
            command_id,
            ..
        } = request;
        let (identity, owner) = local_owner(&app, &scope)?;
        let cache = app.state::<DesktopComputerUsePreviewState>();
        let rows = cache
            .0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .list(&owner, &scope, Instant::now());
        let rows = if rows.is_empty() {
            rows
        } else {
            check_session(&app, &identity, &scope, design, trace.clone())?;
            cache
                .0
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .list(&owner, &scope, Instant::now())
        };
        check_local(&app, &identity)?;
        CommandResponseEnvelope::succeeded(trace, command_id, rows).map_err(|_| UNAVAILABLE)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadRequest {
    scope: ComputerUsePreviewScope,
    #[serde(default)]
    design: bool,
    preview_ref: String,
}

#[tauri::command]
pub(crate) async fn computer_use_preview_read(
    app: AppHandle,
    webview: Webview,
    request: CommandEnvelope<ReadRequest>,
) -> Result<Response, &'static str> {
    validate_request(&webview, &request, READ)?;
    let ReadRequest { scope, design, preview_ref } = request.payload;
    if !is_id(&preview_ref) {
        return Err(UNAVAILABLE);
    }
    tauri::async_runtime::spawn_blocking(move || {
        let (identity, owner) = local_owner(&app, &scope)?;
        check_session(&app, &identity, &scope, design, request.trace)?;
        let state = app.state::<DesktopComputerUsePreviewState>();
        let bytes = state
            .0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .read(&owner, &scope, &preview_ref, Instant::now())
            .ok_or(UNAVAILABLE)?;
        check_local(&app, &identity)?;
        Ok(Response::new(bytes))
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn owner() -> Owner {
        Owner {
            person: "person".into(),
            principal: "device".into(),
            workspace: "private".into(),
            identity_epoch: "login".into(),
        }
    }

    fn native_scope(session: &str) -> ComputerUsePreviewScope {
        ComputerUsePreviewScope::Beichen {
            workspace_id: "private".into(),
            session_id: session.into(),
        }
    }

    fn capture(
        owner: Owner,
        scope: ComputerUsePreviewScope,
        name: &str,
        size: usize,
        observed: Instant,
        current: Arc<AtomicBool>,
    ) -> Entry {
        let row = match &scope {
            ComputerUsePreviewScope::Beichen { .. } => ComputerUsePreviewRow::Beichen {
                request_id: "conversation-1".into(),
            },
            ComputerUsePreviewScope::Workbench { .. } => ComputerUsePreviewRow::Workbench {
                turn_id: "1".repeat(32),
                turn_epoch: "2".repeat(32),
                attempt_id: "3".repeat(32),
            },
        };
        Entry {
            owner,
            scope,
            expires: observed + PREVIEW_TTL,
            receipt: PreviewReceipt {
                row,
                preview_ref: name.to_owned(),
                captured_at_unix_ms: 1,
                expires_at_unix_ms: 120_001,
                available: true,
            },
            image: Some(LiveImage {
                png: vec![7; size],
                worker_current: Box::new(move || current.load(Ordering::Acquire)),
                retired: Arc::new(Notify::new()),
            }),
        }
    }

    #[test]
    fn receipts_fence_host_session_project_worker_and_identity() {
        let now = Instant::now();
        let scope = native_scope("a");
        let owner = owner();
        let current = Arc::new(AtomicBool::new(true));
        let mut cache = Receipts::default();
        cache.record(
            capture(
                owner.clone(),
                scope.clone(),
                "one",
                50,
                now,
                Arc::clone(&current),
            ),
            now,
        );
        let workbench = ComputerUsePreviewScope::Workbench {
            project_id: "a".repeat(32),
            conversation_id: "b".repeat(32),
            owner_epoch: 1,
        };
        cache.record(
            capture(
                owner.clone(),
                workbench.clone(),
                "two",
                50,
                now,
                Arc::clone(&current),
            ),
            now,
        );
        assert!(
            cache
                .read(&owner, &native_scope("other"), "one", now)
                .is_none()
        );
        assert!(cache.read(&owner, &workbench, "one", now).is_none());
        let old = ComputerUsePreviewScope::Workbench {
            project_id: "a".repeat(32),
            conversation_id: "b".repeat(32),
            owner_epoch: 2,
        };
        assert!(cache.list(&owner, &old, now).is_empty());
        assert_eq!(
            cache.read(&owner, &workbench, "two", now),
            Some(vec![7; 50])
        );
        assert_eq!(cache.read(&owner, &scope, "one", now), Some(vec![7; 50]));
        let rows = cache.list(&owner, &workbench, now);
        assert_eq!(
            serde_json::to_value(&rows[0]).unwrap(),
            json!({
                "host":"workbench", "turn_id":"1".repeat(32), "turn_epoch":"2".repeat(32), "attempt_id":"3".repeat(32),
                "preview_ref":"two", "captured_at_unix_ms":1, "expires_at_unix_ms":120001, "available":true,
            })
        );
        current.store(false, Ordering::Release);
        assert!(cache.read(&owner, &workbench, "two", now).is_none());
        assert!(!cache.list(&owner, &scope, now)[0].available);
        let changed = Owner {
            identity_epoch: "another-login".into(),
            ..owner.clone()
        };
        assert!(cache.list(&changed, &scope, now).is_empty());
        assert!(cache.read(&changed, &scope, "one", now).is_none());
    }

    #[test]
    fn expiry_and_capacity_drop_pixels_but_keep_bounded_receipts() {
        let now = Instant::now();
        let scope = native_scope("a");
        let owner = owner();
        let current = Arc::new(AtomicBool::new(true));
        let mut cache = Receipts::default();
        for id in ["one", "two", "three"] {
            cache.record(
                capture(
                    owner.clone(),
                    scope.clone(),
                    id,
                    MAX_IMAGE_BYTES,
                    now,
                    Arc::clone(&current),
                ),
                now,
            );
        }
        assert!(cache.read(&owner, &scope, "one", now).is_none());
        assert_eq!(
            cache
                .list(&owner, &scope, now)
                .iter()
                .map(|row| row.available)
                .collect::<Vec<_>>(),
            [false, true, true]
        );
        assert!(
            cache
                .read(&owner, &scope, "three", now + PREVIEW_TTL)
                .is_none()
        );
        for index in 0..MAX_RECEIPTS {
            cache.record(
                capture(
                    owner.clone(),
                    scope.clone(),
                    &index.to_string(),
                    50,
                    now,
                    Arc::clone(&current),
                ),
                now,
            );
        }
        assert_eq!(cache.list(&owner, &scope, now).len(), MAX_RECEIPTS);
        assert!(
            cache
                .list(&owner, &scope, now)
                .iter()
                .all(|row| row.preview_ref != "three")
        );
    }
}
