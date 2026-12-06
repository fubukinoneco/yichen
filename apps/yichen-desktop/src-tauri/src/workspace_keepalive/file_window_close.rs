use super::*;
use std::sync::Weak;
use yichen_contracts::LocalFileWindowCloseAck;
use crate::workspace_connections::PendingFileWindowClose;

#[derive(Default)]
pub(in crate::interconnect_runtime) struct FileWindowCloseDispatcher {
    gates: Mutex<std::collections::BTreeMap<String, Weak<Mutex<()>>>>,
    wake: Mutex<Option<thread::Thread>>,
    requested: AtomicBool,
}
impl FileWindowCloseDispatcher {
    pub(in crate::interconnect_runtime) fn install_wake(&self, thread: thread::Thread) -> Result<(), &'static str> {
        *self.wake.lock().map_err(|_| "local_files.unavailable")? = Some(thread);
        Ok(())
    }
    fn request_flush(&self) -> Result<(), &'static str> {
        self.requested.store(true, Ordering::Release);
        if let Some(thread) = self.wake.lock().map_err(|_| "local_files.unavailable")?.as_ref() { thread.unpark(); }
        Ok(())
    }
    pub(in crate::interconnect_runtime) fn take_request(&self) -> bool { self.requested.swap(false, Ordering::AcqRel) }
    fn gate(&self, scope: &AuthenticatedInterconnectScope, known: &KnownWorkspaceConnection) -> Result<Arc<Mutex<()>>, &'static str> {
        let binding = PendingFileWindowClose::from_connection(known, &scope.native.device_id, "file-lifecycle")?;
        let key = serde_json::to_string(&serde_json::json!([scope.native.owner_person_id, binding.device_id,
            binding.workspace_id, binding.server_id, binding.server_public_key, binding.member_id]))
            .map_err(|_| "local_files.unavailable")?;
        let mut gates = self.gates.lock().map_err(|_| "local_files.unavailable")?;
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(&key).and_then(Weak::upgrade) { return Ok(gate); }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(key, Arc::downgrade(&gate));
        Ok(gate)
    }
}

pub(crate) async fn workspace_local_files_window_close(app: AppHandle, workspace_id: String, window_key: String)
    -> Result<LocalFileWindowCloseAck, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let known = WorkspaceConnectionStore::load(&scope.profile)?.into_iter()
            .find(|connection| connection.workspace_id == workspace_id && connection.kind == WorkspaceEntryKind::Server)
            .ok_or("remote.resource_binding_invalid")?;
        let close = PendingFileWindowClose::from_connection(&known, &scope.native.device_id, &window_key)?;
        identity.check_interconnect_scope(&scope)?;
        WorkspaceConnectionStore::queue_file_window_close(&scope.profile, &known, close)?;
        identity.check_interconnect_scope(&scope)?;
        // The existing native keepalive wakes promptly. Network failure cannot
        // lose the persisted handoff or be misreported as a host-side ACK.
        app.state::<DesktopInterconnectState>().file_window_closes.request_flush()?;
        Ok(LocalFileWindowCloseAck { closed: false, pending: true })
    }).await.map_err(|_| "local_files.unavailable")?
}

fn dispatch_file_window_closes(pending: &[PendingFileWindowClose],
    mut deliver: impl FnMut(&PendingFileWindowClose) -> Result<serde_json::Value, &'static str>,
    mut acknowledge: impl FnMut(&PendingFileWindowClose) -> Result<(), &'static str>) -> Result<(), &'static str> {
    for close in pending {
        if deliver(close)? != serde_json::json!({ "closed": true }) {
            return Err("remote.resource_response_invalid");
        }
        acknowledge(close)?;
    }
    Ok(())
}

fn flush_locked(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope)
    -> Result<(KnownWorkspaceConnection, Option<KnownServerProjection>), &'static str> {
    identity.check_interconnect_scope(scope)?;
    if WorkspaceConnectionStore::load(&scope.profile)?.iter().find(|current| current.workspace_id == known.workspace_id) != Some(known) {
        return Err("remote.request_context_changed");
    }
    let pending = WorkspaceConnectionStore::pending_file_window_closes(&scope.profile, known, &scope.native.device_id)?;
    let mut current = known.clone();
    let mut projection = None;
    dispatch_file_window_closes(&pending, |close| {
        if !close.matches_connection(&current) { return Err("remote.request_context_changed"); }
        let request = WorkspaceRemoteResourceRequest { workspace_id: current.workspace_id.clone(),
            content_id: file_projection::CONTENT_ID.into(), operation: file_projection::WINDOW_CLOSE.into(),
            effect: RemoteRequestEffect::ReadOnly, idempotency_key: None,
            arguments: serde_json::json!({ "window_key": close.window_key }) };
        let outcome = invoke_known_server_resource_scoped_unqueued(identity, runtime, &current, request, scope)?;
        let result = outcome.resource_result.map_err(|_| "local_files.window_release_pending")?;
        if let Some(update) = outcome.projection_update {
            current = update.updated_connection.clone();
            projection = Some(update);
        }
        Ok(result.data)
    }, |close| {
        identity.check_interconnect_scope(scope)?;
        WorkspaceConnectionStore::acknowledge_file_window_close(&scope.profile, close)
    })?;
    Ok((current, projection))
}

pub(in crate::interconnect_runtime) fn flush_pending_closes(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
    let gate = runtime.file_window_closes.gate(scope, known)?;
    let _dispatch = gate.lock().map_err(|_| "local_files.unavailable")?;
    let (_, projection) = flush_locked(identity, runtime, known, scope)?;
    if let Some(update) = projection {
        commit_authenticated_connection(identity, runtime, scope, Some(known),
            update.updated_connection, update.selected_locator.as_ref())?;
    }
    Ok(())
}

pub(in crate::interconnect_runtime) fn invoke_file_window_open(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection, resource: WorkspaceRemoteResourceRequest, scope: &AuthenticatedInterconnectScope)
    -> Result<KnownServerResourceInvocation, &'static str> {
    identity.check_interconnect_scope(scope)?;
    resource.validate().map_err(|_| "remote.resource_request_invalid")?;
    let (_, effect) = server_resource_policy(&resource)?;
    if known.kind != WorkspaceEntryKind::Server || known.workspace_id != resource.workspace_id || resource.effect != effect {
        return Err("remote.resource_binding_invalid");
    }
    let gate = runtime.file_window_closes.gate(scope, known)?;
    let _dispatch = gate.lock().map_err(|_| "local_files.unavailable")?;
    let (current, projection) = flush_locked(identity, runtime, known, scope)?;
    let mut outcome = invoke_known_server_resource_scoped_unqueued(identity, runtime, &current, resource, scope)?;
    if outcome.projection_update.is_none() { outcome.projection_update = projection; }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn close(key: &str) -> PendingFileWindowClose {
        PendingFileWindowClose { device_id: "a".repeat(32), workspace_id: "b".repeat(32),
            server_id: "c".repeat(32), server_public_key: "d".repeat(64),
            member_id: "e".repeat(32), window_key: key.into() }
    }

    #[test]
    fn file_window_pending_close_host_ack_and_persistence_precede_the_next_open() {
        let events = RefCell::new(Vec::new());
        let pending = [close("one"), close("two")];
        let open = || -> Result<(), &'static str> {
            dispatch_file_window_closes(&pending,
                |close| { events.borrow_mut().push(format!("host:{}", close.window_key)); Ok(serde_json::json!({"closed":true})) },
                |close| { events.borrow_mut().push(format!("persist:{}", close.window_key)); Ok(()) })?;
            events.borrow_mut().push("open".into());
            Ok(())
        };
        open().unwrap();
        assert_eq!(*events.borrow(), ["host:one", "persist:one", "host:two", "persist:two", "open"]);
        events.borrow_mut().clear();
        let failed = || -> Result<(), &'static str> {
            dispatch_file_window_closes(&pending, |_| Ok(serde_json::json!({"closed":true})),
                |_| Err("workspace.connection_store_unavailable"))?;
            events.borrow_mut().push("open".into()); Ok(())
        };
        assert_eq!(failed(), Err("workspace.connection_store_unavailable"));
        assert!(events.borrow().is_empty(), "a lost durable ACK prevents quota admission; replay is idempotent");
        assert_eq!(dispatch_file_window_closes(&pending, |_| Ok(serde_json::json!({"closed":false,"pending":true})),
            |_| { events.borrow_mut().push("ack".into()); Ok(()) }), Err("remote.resource_response_invalid"));
        assert!(events.borrow().is_empty(), "the renderer's pending ACK is never accepted as a host release");
    }
}
