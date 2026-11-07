use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{
    BrowserCloseRequest, BrowserExecutionReconcileRequest, BrowserRestoreRequest,
    BrowserServiceCallerAuthorityRef, BrowserServiceGeneration, BrowserServiceOperationCorrelationRef,
    BrowserSnapshotRequest, BrowserSurfaceBounds, BrowserSurfaceRegion, BrowserSurfaceSyncRequest,
    BrowserSurfaceUnloadRequest, CommandEnvelope, CommandOutcome,
};

use super::loopback::LoopbackFixture;
use crate::auth::DesktopIdentityState;
use crate::browser::*;
use crate::browser_service::admission::{BEICHEN_BROWSER_NAMESPACE, BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice};
use crate::browser_service::{BrowserServiceHost, backend, navigation};
use crate::ipc;
use crate::mode::DesktopModeState;

const READY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct DocumentState {
    token: String,
    input: String,
    counter: u64,
    visibility: String,
}

fn command<T>(name: &str, payload: T) -> Result<CommandEnvelope<T>, &'static str> {
    CommandEnvelope::new(ipc::fresh_trace()?, format!("b7-{}", ipc::random_hex(8)?), name, payload)
        .map_err(|_| "browser_service.real_e2e_controlled_request_invalid")
}

async fn document(webview: &Webview<tauri::Wry>) -> Result<DocumentState, &'static str> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    webview.eval_with_callback(
        "JSON.stringify({token:window.__b7_token,input:document.querySelector('#b7-input').value,counter:window.__b7_counter,visibility:document.visibilityState})",
        move |raw| {
            if let Ok(mut sender) = sender.lock() && let Some(sender) = sender.take() {
                let _ = sender.send(raw);
            }
        },
    ).map_err(|_| "browser_service.real_e2e_controlled_probe_failed")?;
    let raw = tokio::time::timeout(READY_TIMEOUT, receiver).await
        .map_err(|_| "browser_service.real_e2e_controlled_probe_timeout")?
        .map_err(|_| "browser_service.real_e2e_controlled_probe_failed")?;
    let encoded: String = serde_json::from_str(&raw).map_err(|_| "browser_service.real_e2e_controlled_probe_invalid")?;
    serde_json::from_str(&encoded).map_err(|_| "browser_service.real_e2e_controlled_probe_invalid")
}

async fn advancing_document(webview: &Webview<tauri::Wry>, previous: u64) -> Result<DocumentState, &'static str> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let state = document(webview).await?;
        if state.counter > previous { return Ok(state); }
        if tokio::time::Instant::now() >= deadline {
            return Err("browser_service.real_e2e_controlled_counter_stopped");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn sync_request(id: &str) -> Result<CommandEnvelope<BrowserSurfaceSyncRequest>, &'static str> {
    command(BROWSER_SURFACE_SYNC_COMMAND, BrowserSurfaceSyncRequest {
        browser_instance_id: id.to_owned(), surface_session_id: "b7-local-view".to_owned(),
        bounds: BrowserSurfaceBounds { x: 0, y: 0, width: 640, height: 360 },
        opacity_percent: 100, visible: true,
        visible_regions: vec![BrowserSurfaceRegion { x: 0, y: 0, width: 640, height: 360 }],
    })
}

pub(super) async fn run(app: &AppHandle, fixture: &LoopbackFixture, data_root: &Path) -> Result<Value, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let mode = app.state::<DesktopModeState>();
    let context = authenticated_browser_context(&identity)?
        .ok_or("browser_service.real_e2e_controlled_isolated_identity_required")?;
    let profile = std::fs::canonicalize(&context.profile_directory)
        .map_err(|_| "browser_service.real_e2e_controlled_profile_unavailable")?;
    if !profile.starts_with(data_root) {
        return Err("browser_service.real_e2e_controlled_isolated_identity_required");
    }
    let host = app.state::<BrowserServiceHost>();
    let runtime = host.current_runtime(&identity, &mode)
        .map_err(|_| "browser_service.real_e2e_controlled_runtime_unavailable")?;
    let claim = BrowserServiceCallerAuthorityRef {
        authority_namespace: BEICHEN_BROWSER_NAMESPACE.to_owned(), subject_ref: "b7-synthetic-task".to_owned(),
        correlation_ref: BrowserServiceOperationCorrelationRef::new("b7-synthetic-open").unwrap(),
        generation: BrowserServiceGeneration::new(1).unwrap(),
    };
    let authorization = runtime.admission.issue(BrowserServiceAuthenticatedCaller::from_local_adapter(claim.clone())?, BrowserServiceCommandSlice::Open);
    let caller = runtime.admission.admit(&authorization, &claim, BrowserServiceCommandSlice::Open)
        .map_err(|_| "browser_service.real_e2e_controlled_admission_failed")?;
    let lease = navigation::acquire(app, &runtime.surfaces, &runtime.sessions, &caller, ipc::unix_time_ms()?, 120_000).await
        .map_err(|_| "browser_service.real_e2e_controlled_acquire_failed")?.lease;
    let cancelled = AtomicBool::new(false);
    let url = fixture.url("/controlled")?;
    let mut opened = Vec::new();
    let outcome = async {
        // The only network exception is the existing compiled-in exact-port
        // loopback fixture. This lower-layer opening does not prove the
        // production Host.open DNS preflight or the Workbench adapter.
        for _ in 0..3 {
            let page = navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, READY_TIMEOUT, &cancelled),
                &caller, &lease, &url, fixture.grant(&url)?).await
                .map_err(|_| "browser_service.real_e2e_controlled_open_failed")?;
            opened.push(page);
        }
        if !matches!(navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, READY_TIMEOUT, &cancelled),
            &caller, &lease, &url, fixture.grant(&url)?).await,
            Err(navigation::NavigationError::Browser("browser_service.instance_limit_reached"))) {
            return Err("browser_service.real_e2e_controlled_fourth_not_denied");
        }
        let id = opened[0].browser_instance_id.clone();
        let browser = app.state::<DesktopBrowserState>();
        let listed = browser.handle_snapshot(command(BROWSER_SNAPSHOT_COMMAND, BrowserSnapshotRequest {})?, Some(context.clone()), true)?;
        let CommandOutcome::Succeeded { data: listed } = listed.outcome else { return Err("browser_service.real_e2e_controlled_snapshot_failed"); };
        if listed.instances.iter().filter(|instance| instance.is_beichen_controlled()).count() != 3
            || app.get_webview(&surface_label(&id)).is_none()
            || app.get_webview_window(&surface_label(&id)).is_some()
        { return Err("browser_service.real_e2e_controlled_mapping_invalid"); }
        let webview = runtime.surfaces.webview(app, &id)?;
        let initial = document(&webview).await?;
        let hidden = advancing_document(&webview, initial.counter).await?;
        if hidden.visibility != "hidden" || hidden.counter <= initial.counter || hidden.token != initial.token {
            return Err("browser_service.real_e2e_controlled_background_not_running");
        }
        browser.handle_surface_sync(app, sync_request(&id)?, Some(context.clone()), true)?;
        let attached = app.get_webview(&surface_label(&id)).ok_or("browser_service.real_e2e_controlled_mapping_invalid")?;
        // Use the original browser module's native child lookup, not the
        // service action port, for a synthetic local-owner input event.
        attached.eval("(()=>{const input=document.querySelector('#b7-input');input.value='local-owner-input';input.dispatchEvent(new Event('input',{bubbles:true}));})();")
            .map_err(|_| "browser_service.real_e2e_controlled_input_failed")?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let visible = document(&attached).await?;
        let backend_meta = backend::page_meta(app, &runtime.surfaces, &id).await
            .map_err(|_| "browser_service.real_e2e_controlled_backend_probe_failed")?;
        let observation = backend::observe(app, &runtime.surfaces, &id, 32, 16_384).await
            .map_err(|_| "browser_service.real_e2e_controlled_backend_probe_failed")?;
        if visible.visibility != "visible" || visible.input != "local-owner-input" || visible.token != initial.token
            || backend_meta.document_token != opened[0].meta.document_token
            || !observation.visible_text.contains("Input local-owner-input")
        { return Err("browser_service.real_e2e_controlled_same_document_failed"); }
        browser.handle_surface_unload(app, command(BROWSER_SURFACE_UNLOAD_COMMAND, BrowserSurfaceUnloadRequest { browser_instance_id: id.clone() })?, Some(context.clone()), true)?;
        browser.handle_execution_reconcile(app, command(BROWSER_EXECUTION_RECONCILE_COMMAND, BrowserExecutionReconcileRequest { running_browser_instance_ids: vec![] })?, Some(context.clone()), true)?;
        let detached = advancing_document(&webview, visible.counter).await?;
        if detached.visibility != "hidden" || detached.counter <= visible.counter || detached.input != visible.input || detached.token != initial.token {
            return Err("browser_service.real_e2e_controlled_detach_stopped_page");
        }
        browser.handle_surface_sync(app, sync_request(&id)?, Some(context.clone()), true)?;
        if document(&webview).await?.token != initial.token {
            return Err("browser_service.real_e2e_controlled_reopen_reloaded");
        }
        runtime.surfaces.real_e2e_hold_close(&id, true)?;
        let failed_end = host.end_local_controlled_instance(app, &identity, &mode, command(BROWSER_END_CONTROLLED_INSTANCE_COMMAND, BrowserCloseRequest { browser_instance_id: id.clone() })?).await;
        if failed_end.is_ok() || !runtime.surfaces.contains(&id)? || app.get_webview(&surface_label(&id)).is_none() {
            return Err("browser_service.real_e2e_controlled_failed_close_freed_slot");
        }
        if !matches!(runtime.sessions.page_command(&caller, &lease, &opened[0].page, ipc::unix_time_ms()?),
            Err(crate::browser_service::sessions::SessionError::LeaseClosing)) {
            return Err("browser_service.real_e2e_controlled_closing_accepts_commands");
        }
        for page in opened.iter().skip(1) {
            runtime.sessions.page_command(&caller, &lease, &page.page, ipc::unix_time_ms()?)
                .map_err(|_| "browser_service.real_e2e_controlled_failed_close_touched_sibling")?;
            backend::page_meta(app, &runtime.surfaces, &page.browser_instance_id).await
                .map_err(|_| "browser_service.real_e2e_controlled_failed_close_touched_sibling")?;
        }
        if !matches!(navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, READY_TIMEOUT, &cancelled),
            &caller, &lease, &url, fixture.grant(&url)?).await,
            Err(navigation::NavigationError::Browser("browser_service.instance_limit_reached"))) {
            return Err("browser_service.real_e2e_controlled_failed_close_freed_slot");
        }
        runtime.surfaces.real_e2e_hold_close(&id, false)?;
        let close_deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        while runtime.surfaces.contains(&id)? || !runtime.sessions.pending_page_closes()
            .map_err(|_| "browser_service.real_e2e_controlled_cleanup_failed")?.is_empty()
        {
            if tokio::time::Instant::now() >= close_deadline {
                return Err("browser_service.real_e2e_controlled_pending_close_not_retried");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Now exercise a successful local-owner end on a sibling, including
        // its original Host.close typed receipt validation.
        let second_id = opened[1].browser_instance_id.clone();
        let ended = host.end_local_controlled_instance(app, &identity, &mode, command(BROWSER_END_CONTROLLED_INSTANCE_COMMAND, BrowserCloseRequest { browser_instance_id: second_id.clone() })?).await?;
        let CommandOutcome::Succeeded { data: ended } = ended.outcome else { return Err("browser_service.real_e2e_controlled_end_failed"); };
        if ended.instances.iter().any(|instance| instance.browser_instance_id == id || instance.browser_instance_id == second_id)
            || app.get_webview(&surface_label(&id)).is_some() || app.get_webview(&surface_label(&second_id)).is_some()
            || runtime.surfaces.contains(&id)? || runtime.surfaces.contains(&second_id)? || app.get_window("main").is_none()
        { return Err("browser_service.real_e2e_controlled_end_not_physical"); }
        for page in opened.iter().skip(2) {
            backend::page_meta(app, &runtime.surfaces, &page.browser_instance_id).await
                .map_err(|_| "browser_service.real_e2e_controlled_end_touched_other_page")?;
        }
        if browser.handle_restore(command(BROWSER_RESTORE_COMMAND, BrowserRestoreRequest { browser_instance_id: id, initial_url: Some(url.clone()) })?, Some(context.clone()), true).is_ok() {
            return Err("browser_service.real_e2e_controlled_expired_restore_allowed");
        }
        let replacement = navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, READY_TIMEOUT, &cancelled),
            &caller, &lease, &url, fixture.grant(&url)?).await
            .map_err(|_| "browser_service.real_e2e_controlled_end_slot_not_released")?;
        if replacement.meta.document_token == opened[0].meta.document_token {
            return Err("browser_service.real_e2e_controlled_replacement_not_new");
        }
        Ok(json!({"native_classification":true,"concurrent_limit":3,"fourth_denied":true,
            "same_child_document_and_input":true,"background_counter_advanced":true,"close_view_keeps_running":true,
            "owner_end_physical_close_and_receipt":true,"owner_end_preserves_other_pages":true,
            "failed_close_keeps_slot_and_siblings":true,"maintenance_confirms_only_original_page":true,
            "ended_slot_reused":true,"expired_restore_rejected":true}))
    }.await;
    // Clear the process-local fault hold even if an assertion failed, so this
    // same isolated acceptance process can still honor physical cleanup.
    for page in &opened {
        if runtime.surfaces.contains(&page.browser_instance_id)? {
            let _ = runtime.surfaces.real_e2e_hold_close(&page.browser_instance_id, false);
        }
    }
    let cleanup = navigation::release(app, &runtime.surfaces, &runtime.sessions, &caller, &lease).await;
    if cleanup.is_err() { return Err("browser_service.real_e2e_controlled_cleanup_failed"); }
    outcome
}
