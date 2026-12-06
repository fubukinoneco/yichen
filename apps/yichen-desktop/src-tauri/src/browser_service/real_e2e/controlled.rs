use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{
    BROWSER_SERVICE_WAIT_OPERATION,
    BrowserCloseRequest, BrowserExecutionReconcileRequest, BrowserRestoreRequest,
    BrowserServiceCallerAuthorityRef, BrowserServiceDisposition, BrowserServiceGeneration,
    BrowserServiceOperationCorrelationRef, BrowserServiceRequestContext, BrowserServiceWaitCondition,
    BrowserServiceWaitRequest, BrowserServiceWaitResult,
    BrowserSnapshotRequest, BrowserSurfaceBounds, BrowserSurfaceRegion, BrowserSurfaceSyncRequest,
    BrowserSurfaceUnloadRequest, CommandEnvelope, CommandOutcome,
};
use yichen_webview_native::{ChildSurfaceVisibility, child_surface_visibility};

use super::loopback::LoopbackFixture;
use crate::auth::DesktopIdentityState;
use crate::browser::*;
use crate::browser_service::admission::{BEICHEN_BROWSER_NAMESPACE, BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice};
use crate::browser_service::{BrowserServiceHost, backend, navigation};
use crate::ipc;
use crate::mode::DesktopModeState;

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const DOM_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(5);
const DOM_POLL_INTERVAL: Duration = Duration::from_millis(250);
const DOM_PROBE_TIMEOUT: &str = "browser_service.real_e2e_controlled_dom_probe_timeout";
const WAIT_REQUEST_TIMEOUT_MS: u32 = 300;
const WAIT_NATIVE_PROBE_DELAY_MS: u64 = 1_200;

#[derive(Deserialize)]
struct DocumentState {
    token: String,
    input: String,
    counter: u64,
    visibility: String,
}

#[derive(Deserialize)]
struct WaitProbeState {
    elapsed_ms: u64,
    ready: bool,
}

fn command<T>(name: &str, payload: T) -> Result<CommandEnvelope<T>, &'static str> {
    CommandEnvelope::new(ipc::fresh_trace()?, format!("b7-{}", ipc::random_hex(8)?), name, payload)
        .map_err(|_| "browser_service.real_e2e_controlled_request_invalid")
}

async fn fixture_readback<T: DeserializeOwned>(
    webview: &Webview<tauri::Wry>,
    script: &str,
) -> Result<T, &'static str> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    webview.eval_with_callback(
        script,
        move |raw| {
            if let Ok(mut sender) = sender.lock() && let Some(sender) = sender.take() {
                let _ = sender.send(raw);
            }
        },
    ).map_err(|_| "browser_service.real_e2e_controlled_probe_failed")?;
    let raw = tokio::time::timeout(READY_TIMEOUT, receiver).await
        .map_err(|_| DOM_PROBE_TIMEOUT)?
        .map_err(|_| "browser_service.real_e2e_controlled_probe_failed")?;
    let encoded: String = serde_json::from_str(&raw).map_err(|_| "browser_service.real_e2e_controlled_probe_invalid")?;
    serde_json::from_str(&encoded).map_err(|_| "browser_service.real_e2e_controlled_probe_invalid")
}

async fn document(webview: &Webview<tauri::Wry>) -> Result<DocumentState, &'static str> {
    fixture_readback(
        webview,
        "JSON.stringify({token:window.__b7_token,input:document.querySelector('#b7-input').value,counter:window.__b7_counter,visibility:document.visibilityState})",
    )
    .await
}

async fn arm_delayed_wait_probe(webview: &Webview<tauri::Wry>) -> Result<(), &'static str> {
    // The production read-only page_meta probe reads document.title. Delay its
    // next actual renderer evaluation, not just when the condition turns true.
    let script = format!(
        r#"JSON.stringify((()=>{{
            const title = document.title;
            window.__b7_wait_probe = null;
            Object.defineProperty(document, "title", {{configurable: true, get() {{
                delete document.title;
                const start = performance.now();
                while (performance.now() - start < {WAIT_NATIVE_PROBE_DELAY_MS}) {{}}
                window.__b7_wait_probe = {{
                    elapsed_ms: Math.round(performance.now() - start),
                    ready: ["interactive", "complete"].includes(document.readyState),
                }};
                return title;
            }}}});
            return true;
        }})())"#,
    );
    if !fixture_readback::<bool>(webview, &script).await? {
        return Err("browser_service.real_e2e_wait_probe_not_armed");
    }
    Ok(())
}

async fn wait_for_document(
    webview: &Webview<tauri::Wry>,
    stage: &'static str,
    condition: impl Fn(&DocumentState) -> bool,
    mismatch_code: &'static str,
) -> Result<DocumentState, &'static str> {
    let deadline = tokio::time::Instant::now() + DOM_OBSERVATION_TIMEOUT;
    loop {
        if tokio::time::Instant::now() >= deadline {
            eprintln!("[browser-real-e2e] controlled {stage}: DOM condition did not match");
            return Err(mismatch_code);
        }
        let state = match tokio::time::timeout_at(deadline, document(webview)).await {
            Ok(result) => result,
            Err(_) => Err(DOM_PROBE_TIMEOUT),
        }
        .map_err(|code| {
            eprintln!("[browser-real-e2e] controlled {stage}: {code}");
            code
        })?;
        if condition(&state) {
            return Ok(state);
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + DOM_POLL_INTERVAL))
            .await;
    }
}

async fn advancing_document_counter(
    webview: &Webview<tauri::Wry>,
    stage: &'static str,
    previous: u64,
) -> Result<DocumentState, &'static str> {
    wait_for_document(
        webview,
        stage,
        |state| state.counter > previous,
        "browser_service.real_e2e_controlled_counter_stopped",
    )
    .await
}

pub(super) async fn require_native_visibility(
    webview: &Webview<tauri::Wry>,
    stage: &'static str,
    expected: bool,
) -> Result<ChildSurfaceVisibility, &'static str> {
    eprintln!("[browser-real-e2e] controlled {stage}: reading native visibility expected={expected}");
    let (sender, receiver) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| {
            let _ = sender.send(child_surface_visibility(&platform.controller()));
        })
        .map_err(|_| "browser_service.real_e2e_controlled_native_visibility_dispatch_failed")?;
    let native = tokio::time::timeout(READY_TIMEOUT, receiver)
        .await
        .map_err(|_| "browser_service.real_e2e_controlled_native_visibility_timeout")?
        .map_err(|_| "browser_service.real_e2e_controlled_native_visibility_callback_lost")?
        .map_err(|error| {
            eprintln!("[browser-real-e2e] controlled {stage}: native visibility read failed: {error:?}");
            "browser_service.real_e2e_controlled_native_visibility_unavailable"
        })?;
    eprintln!("[browser-real-e2e] controlled {stage}: {native:?}");
    if native.controller_visible != expected
        || native.hwnd_style_visible != expected
        || native.hwnd_visible != expected
    {
        return Err("browser_service.real_e2e_controlled_native_visibility_mismatch");
    }
    Ok(native)
}

fn visibility_evidence(
    stage: &'static str,
    native: ChildSurfaceVisibility,
    document: &DocumentState,
) -> Value {
    // WebView2's document visibility is diagnostic; the native controller and
    // child HWND are authoritative about whether the local view is displayed.
    let dom = match document.visibility.as_str() {
        "visible" => "visible",
        "hidden" => "hidden",
        _ => "other",
    };
    let dom_matches_native = dom == if native.controller_visible { "visible" } else { "hidden" };
    eprintln!("[browser-real-e2e] controlled {stage}: DOM={dom} matches_native={dom_matches_native}");
    json!({
        "controller_visible": native.controller_visible,
        "hwnd_style_visible": native.hwnd_style_visible,
        "hwnd_visible": native.hwnd_visible,
        "document_visibility": dom,
        "document_visibility_matches_native": dom_matches_native,
    })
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
    if !context.identity_directory.starts_with(data_root) {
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
    let lease = navigation::acquire(&runtime.surfaces, &runtime.sessions, &caller, ipc::unix_time_ms()?, 120_000)
        .map_err(|_| "browser_service.real_e2e_controlled_acquire_failed")?.lease;
    let cancelled = AtomicBool::new(false);
    let url = fixture.url("/controlled")?;
    let mut opened = Vec::new();
    let outcome = async {
        // The only network exception is the existing compiled-in exact-port
        // loopback fixture. This lower-layer opening does not prove the
        // production Host.open DNS preflight or the Workbench adapter.
        for _ in 0..3 {
            let page = navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies, READY_TIMEOUT, &cancelled),
                &caller, &lease, &url, fixture.grant(&url)?).await
                .map_err(|_| "browser_service.real_e2e_controlled_open_failed")?;
            opened.push(page);
        }
        if !matches!(navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies, READY_TIMEOUT, &cancelled),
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
        let initial_native = require_native_visibility(&webview, "initial", false).await?;
        let initial = wait_for_document(
            &webview,
            "initial",
            |_| true,
            "browser_service.real_e2e_controlled_document_unavailable",
        ).await?;
        let initial_visibility = visibility_evidence("initial", initial_native, &initial);
        let hidden = advancing_document_counter(&webview, "initial_background", initial.counter).await?;
        require_native_visibility(&webview, "initial_background", false).await?;
        if hidden.token != initial.token {
            return Err("browser_service.real_e2e_controlled_background_not_running");
        }
        browser.handle_surface_sync(app, sync_request(&id)?, Some(context.clone()), true)?;
        let attached = app.get_webview(&surface_label(&id)).ok_or("browser_service.real_e2e_controlled_mapping_invalid")?;
        let attached_native = require_native_visibility(&attached, "attach", true).await?;
        // Use the original browser module's native child lookup, not the
        // service action port, for a synthetic local-owner input event.
        attached.eval("(()=>{const input=document.querySelector('#b7-input');input.value='local-owner-input';input.dispatchEvent(new Event('input',{bubbles:true}));})();")
            .map_err(|_| "browser_service.real_e2e_controlled_input_failed")?;
        let visible = wait_for_document(
            &attached,
            "attach",
            |state| state.input == "local-owner-input",
            "browser_service.real_e2e_controlled_attach_state_unconfirmed",
        ).await?;
        let attached_visibility = visibility_evidence("attach", attached_native, &visible);
        let backend_meta = backend::page_meta(app, &runtime.surfaces, &id).await
            .map_err(|_| "browser_service.real_e2e_controlled_backend_probe_failed")?;
        let observation = backend::observe(app, &runtime.surfaces, &id, 32, 16_384).await
            .map_err(|_| "browser_service.real_e2e_controlled_backend_probe_failed")?;
        if visible.token != initial.token
            || backend_meta.document_token != opened[0].meta.document_token
            || !observation.visible_text.contains("Input local-owner-input")
        { return Err("browser_service.real_e2e_controlled_same_document_failed"); }
        browser.handle_surface_unload(app, command(BROWSER_SURFACE_UNLOAD_COMMAND, BrowserSurfaceUnloadRequest { browser_instance_id: id.clone() })?, Some(context.clone()), true)?;
        browser.handle_execution_reconcile(app, command(BROWSER_EXECUTION_RECONCILE_COMMAND, BrowserExecutionReconcileRequest { running_browser_instance_ids: vec![] })?, Some(context.clone()), true)?;
        require_native_visibility(&webview, "detach", false).await?;
        let detached_start = wait_for_document(
            &webview,
            "detach",
            |_| true,
            "browser_service.real_e2e_controlled_document_unavailable",
        ).await?;
        // Do not count ticks that happened before the view actually hid.
        let detached = advancing_document_counter(&webview, "detached_background", detached_start.counter).await?;
        let detached_native = require_native_visibility(&webview, "detached_background", false).await?;
        let detached_visibility = visibility_evidence("detach", detached_native, &detached);
        if detached.input != visible.input || detached.token != initial.token {
            return Err("browser_service.real_e2e_controlled_detach_stopped_page");
        }
        browser.handle_surface_sync(app, sync_request(&id)?, Some(context.clone()), true)?;
        let reopened_native = require_native_visibility(&webview, "reopen", true).await?;
        let reopened = wait_for_document(
            &webview,
            "reopen",
            |_| true,
            "browser_service.real_e2e_controlled_document_unavailable",
        ).await?;
        let reopened_visibility = visibility_evidence("reopen", reopened_native, &reopened);
        if reopened.token != initial.token || reopened.input != visible.input {
            return Err("browser_service.real_e2e_controlled_reopen_reloaded");
        }
        let wait_ready = async |correlation: &str, timeout_ms| -> Result<BrowserServiceWaitResult, &'static str> {
            let mut wait_claim = claim.clone();
            wait_claim.correlation_ref = BrowserServiceOperationCorrelationRef::new(correlation)
                .map_err(|_| "browser_service.real_e2e_wait_request_invalid")?;
            let authorization = runtime.admission.issue(
                BrowserServiceAuthenticatedCaller::from_local_adapter(wait_claim.clone())?,
                BrowserServiceCommandSlice::Wait,
            );
            let request = command(BROWSER_SERVICE_WAIT_OPERATION, BrowserServiceWaitRequest {
                context: BrowserServiceRequestContext::current(wait_claim),
                lease: lease.clone(),
                page: opened[0].page.clone(),
                condition: BrowserServiceWaitCondition::PageReady,
                timeout_ms,
            })?;
            let response = host.wait(&authorization, app, &identity, &mode, request).await?;
            let CommandOutcome::Succeeded { data } = response.outcome else {
                return Err("browser_service.real_e2e_wait_result_invalid");
            };
            Ok(data)
        };
        let ready = wait_ready("b7-wait-ready", 3_000).await?;
        if ready.context.disposition != BrowserServiceDisposition::Succeeded
            || !ready.condition_met || ready.page.as_ref().is_none_or(|page| !page.ready)
        {
            return Err("browser_service.real_e2e_wait_ready_not_confirmed");
        }
        arm_delayed_wait_probe(&webview).await?;
        let started = Instant::now();
        let timed_out = wait_ready("b7-wait-late-probe", WAIT_REQUEST_TIMEOUT_MS).await?;
        let host_wait_ms = started.elapsed().as_millis();
        if timed_out.context.disposition != BrowserServiceDisposition::TimedOut
            || timed_out.condition_met || timed_out.page.is_some()
            || !timed_out.context.outcome_known || timed_out.context.receipt_ref.is_none()
        {
            return Err("browser_service.real_e2e_wait_late_probe_not_timed_out");
        }
        let native_probe: WaitProbeState = fixture_readback(
            &webview,
            "JSON.stringify(window.__b7_wait_probe)",
        ).await?;
        if !native_probe.ready || native_probe.elapsed_ms < WAIT_NATIVE_PROBE_DELAY_MS
            || host_wait_ms >= u128::from(native_probe.elapsed_ms)
        {
            return Err("browser_service.real_e2e_wait_native_delay_not_proved");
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
        if !matches!(navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies, READY_TIMEOUT, &cancelled),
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
        let replacement = navigation::open(navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies, READY_TIMEOUT, &cancelled),
            &caller, &lease, &url, fixture.grant(&url)?).await
            .map_err(|_| "browser_service.real_e2e_controlled_end_slot_not_released")?;
        if replacement.meta.document_token == opened[0].meta.document_token {
            return Err("browser_service.real_e2e_controlled_replacement_not_new");
        }
        Ok(json!({"native_classification":true,"concurrent_limit":3,"fourth_denied":true,
            "same_child_document_and_input":true,"background_counter_advanced":true,"close_view_keeps_running":true,
            "visibility": {
                "initial": initial_visibility, "attached": attached_visibility,
                "detached": detached_visibility, "reopened": reopened_visibility,
                "hidden_before_and_after_background_ticks": true,
            },
            "owner_end_physical_close_and_receipt":true,"owner_end_preserves_other_pages":true,
            "failed_close_keeps_slot_and_siblings":true,"maintenance_confirms_only_original_page":true,
            "ended_slot_reused":true,"expired_restore_rejected":true,
            "wait_deadline": {
                "timely_probe_succeeded": true,
                "timeout_ms": WAIT_REQUEST_TIMEOUT_MS,
                "host_wait_ms": host_wait_ms,
                "native_probe_ms": native_probe.elapsed_ms,
                "native_probe_completed_ready": native_probe.ready,
                "late_probe_disposition": timed_out.context.disposition,
                "late_probe_outcome_known": timed_out.context.outcome_known,
                "late_probe_receipt_present": timed_out.context.receipt_ref.is_some(),
            }}))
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
