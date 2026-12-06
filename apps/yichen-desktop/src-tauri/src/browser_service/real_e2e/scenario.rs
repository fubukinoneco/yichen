use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserCreateRequest, BrowserServiceCallerAuthorityRef, BrowserServiceGeneration,
    BrowserServiceOperationCorrelationRef, BrowserSurfaceBounds, BrowserSurfaceRegion,
    BrowserSurfaceSyncRequest, CommandEnvelope, CommandOutcome,
};

use super::loopback::{
    LoopbackFixture, PROFILE_CHECK_CROSS_ENTRY, PROFILE_CHECK_FRESH, PROFILE_CHECK_REOPEN,
    PROFILE_CHECK_SAME_SURFACE,
};
use super::profile_probe;
use crate::browser::{
    BROWSER_CREATE_COMMAND, BROWSER_SURFACE_SYNC_COMMAND, BrowserContext, DesktopBrowserState,
    surface_label,
};
use crate::browser_service::backend::{
    self, BackendAction, BackendFindQuery, BackendObservation, BackendPageMeta,
};
use crate::browser_service::admission::BrowserServiceAdmissionIssuer;
use crate::browser_service::navigation::NavigationError;
use crate::browser_service::sessions::BrowserServiceSessions;
use crate::browser_service::surface::{
    BrowserAutomationSurfaceEvidence, BrowserAutomationSurfaces,
};
use crate::browser_service::{BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice};
use crate::ipc;

const PAGE_READY_TIMEOUT: Duration = Duration::from_secs(10);
const SURFACE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const GATE_SCOPE: &str = "browser_service_webview_surface_micro_gate";

struct GateRoots {
    owner_a: BrowserContext,
    owner_b: BrowserContext,
    capture_pending: PathBuf,
}

struct CoreEvidence {
    observed_nodes: usize,
    find_matches: usize,
    click_confirmed: bool,
    cookie_a_same_instance: bool,
    cookie_a_reopened: bool,
    cookie_b_fresh: bool,
    capture_digest: String,
    capture_byte_length: usize,
}

pub(super) async fn run_scenario(
    app: &AppHandle,
    fixture: &LoopbackFixture,
    data_root: &Path,
) -> Value {
    let (mut receipt, core_status) = match run_core_gate(app, fixture, data_root).await {
        Ok(evidence) => (evidence, json!({"status": "passed"})),
        Err(code) => (
            json!({"schema_version": 2, "status": "failed", "scope": GATE_SCOPE, "code": code}),
            json!({"status": "failed", "code": code}),
        ),
    };
    receipt["core_surfaces"] = core_status;

    eprintln!("[browser-real-e2e] microgate: controlled_projection");
    let controlled = match super::controlled::run(app, fixture, data_root).await {
        Ok(mut evidence) => {
            evidence["status"] = json!("passed");
            evidence
        }
        Err(code) => {
            eprintln!("[browser-real-e2e] microgate: controlled_projection failed: {code}");
            if receipt["status"].as_str() == Some("passed") {
                receipt["code"] = json!(code);
            }
            receipt["status"] = json!("failed");
            json!({"status": "failed", "code": code})
        }
    };
    receipt["controlled_instance_projection"] = controlled;
    receipt
}

async fn run_core_gate(
    app: &AppHandle,
    fixture: &LoopbackFixture,
    data_root: &Path,
) -> Result<Value, &'static str> {
    let roots = prepare_gate_roots(data_root)?;
    let surfaces_a = BrowserAutomationSurfaces::new(roots.owner_a.clone());
    let surfaces_b = BrowserAutomationSurfaces::new(roots.owner_b.clone());

    eprintln!("[browser-real-e2e] microgate: personal_to_service_profile");
    let cross_entry =
        run_personal_to_service_profile(app, fixture, &roots.owner_a, &surfaces_a).await;
    if let Err(code) = &cross_entry {
        eprintln!("[browser-real-e2e] microgate: personal_to_service_profile failed: {code}");
    }
    eprintln!("[browser-real-e2e] microgate: core_service_surfaces");
    let primary = run_core_steps(
        app,
        fixture,
        &surfaces_a,
        &surfaces_b,
        &roots,
    )
    .await;
    if let Err(code) = &primary {
        eprintln!("[browser-real-e2e] microgate: core_service_surfaces failed: {code}");
    }
    eprintln!("[browser-real-e2e] microgate: core_surface_cleanup");
    let cleanup = close_all_and_wait(app, [&surfaces_a, &surfaces_b]).await;
    if let Err(code) = &cleanup {
        eprintln!("[browser-real-e2e] microgate: core_surface_cleanup failed: {code}");
    }
    let evidence = match (cross_entry, primary, cleanup) {
        (Ok(true), Ok(evidence), Ok(())) => evidence,
        (_, _, Err(error)) => return Err(error),
        (Err(error), _, Ok(())) | (_, Err(error), Ok(())) => {
            return Err(error);
        }
        (Ok(false), Ok(_), Ok(())) => {
            return Err("browser_service.real_e2e_cross_entry_cookie_missing");
        }
    };
    let profile_a_entries = profile_entry_count(&roots.owner_a)?;
    let profile_b_entries = profile_entry_count(&roots.owner_b)?;
    if profile_a_entries == 0 || profile_b_entries == 0 {
        return Err("browser_service.real_e2e_profile_not_materialized");
    }

    Ok(json!({
        "schema_version": 2,
        "status": "passed",
        "scope": GATE_SCOPE,
        "page": {
            "ready": true,
            "observed_nodes": evidence.observed_nodes,
            "find_matches": evidence.find_matches,
            "click_confirmed": evidence.click_confirmed
        },
        "background": {
            "hidden": true,
            "unfocused": true
        },
        "capture": {
            "content_digest": evidence.capture_digest,
            "byte_length": evidence.capture_byte_length
        },
        "webview_data_directory_isolation": {
            "profile_a_entries": profile_a_entries,
            "profile_b_entries": profile_b_entries,
            "persistent_cookie_a_same_instance": evidence.cookie_a_same_instance,
            "persistent_cookie_a_after_surface_reopen": evidence.cookie_a_reopened,
            "persistent_cookie_b_absent": evidence.cookie_b_fresh
        },
        "identity_profile_reuse": {
            "personal_browser_to_browser_service_persistent_cookie": true
        },
        "cleanup": {
            "registered_surfaces": 0,
            "native_windows": 0,
            "verified": true
        },
        "explicitly_not_proven": [
            "browser_service_host_contract",
            "cross_application_restart_login_persistence",
            "lease_operation_or_artifact_receipt",
            "public_tool_adapter",
            "workbench_or_beichen_integration",
            "g2_or_release_readiness"
        ]
    }))
}

async fn run_personal_to_service_profile(
    app: &AppHandle,
    fixture: &LoopbackFixture,
    context: &BrowserContext,
    service_surfaces: &BrowserAutomationSurfaces,
) -> Result<bool, &'static str> {
    let set_url = fixture.url("/set-a")?;
    let check_url = fixture.url(PROFILE_CHECK_CROSS_ENTRY)?;
    let browser_instance_id = open_personal_surface(app, context, &set_url).await?;

    eprintln!("[browser-real-e2e] microgate: personal_page_ready");
    let deadline = Instant::now() + PAGE_READY_TIMEOUT;
    let ready = loop {
        if app
            .state::<DesktopBrowserState>()
            .real_e2e_navigation_finished(context, &browser_instance_id, &set_url)?
        {
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err("browser_service.real_e2e_personal_browser_ready_timeout");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    if ready.is_ok() {
        profile_probe::report(
            app.get_webview(&surface_label(&browser_instance_id)).ok_or("fixture webview unavailable"),
            context,
            &set_url,
            "personal_seed",
        ).await;
    }
    let release = release_personal_surface(app, &browser_instance_id).await;
    ready?;
    release?;

    eprintln!("[browser-real-e2e] microgate: shared_profile_service_open");
    let service_id = open_hidden(app, fixture, service_surfaces, &check_url).await?;
    let meta = wait_for_page(app, service_surfaces, &service_id, &check_url).await?;
    let observation = observe_document(app, service_surfaces, &service_id, &meta).await?;
    let shared = observation.visible_text.contains("Profile A");
    eprintln!("[browser-real-e2e] profile_check: phase=cross_entry cookie_in_document={shared}");
    profile_probe::report(service_surfaces.webview(app, &service_id), context, &check_url, "cross_entry").await;
    close_one_and_wait(app, service_surfaces, &service_id).await?;
    Ok(shared)
}

async fn open_personal_surface(
    app: &AppHandle,
    context: &BrowserContext,
    initial_url: &str,
) -> Result<String, &'static str> {
    let app_for_command = app.clone();
    let worker_context = context.clone();
    let initial_url = initial_url.to_owned();
    eprintln!("[browser-real-e2e] microgate: personal_native_attach_worker");
    let browser_instance_id = tauri::async_runtime::spawn_blocking(move || {
        let create = CommandEnvelope::new(
            ipc::fresh_trace()?,
            "browser-real-e2e-create",
            BROWSER_CREATE_COMMAND,
            BrowserCreateRequest {
                initial_url: Some(initial_url),
            },
        )
        .map_err(|_| "browser_service.real_e2e_personal_browser_request_invalid")?;
        let browser = app_for_command.state::<DesktopBrowserState>();
        let created = browser.handle_create(create, Some(worker_context.clone()), true)?;
        let CommandOutcome::Succeeded { data } = created.outcome else {
            return Err("browser_service.real_e2e_personal_browser_create_failed");
        };
        let browser_instance_id = data
            .instances
            .last()
            .map(|instance| instance.browser_instance_id.clone())
            .ok_or("browser_service.real_e2e_personal_browser_create_failed")?;
        sync_personal_surface(
            &app_for_command,
            worker_context,
            &browser_instance_id,
            "browser-real-e2e-surface",
        )?;
        Ok(browser_instance_id)
    })
    .await
    .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")??;

    // Exercise the former inline callback lock cycle with an already attached
    // child, without moving native construction onto the UI callback.
    eprintln!("[browser-real-e2e] microgate: personal_native_reclip_ui");
    let app_for_command = app.clone();
    let context = context.clone();
    let reclip_instance_id = browser_instance_id.clone();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let result = sync_personal_surface(
            &app_for_command,
            context,
            &reclip_instance_id,
            "browser-real-e2e-surface-reclip",
        );
        let _ = sender.send(result);
    })
    .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")?;
    receiver
        .await
        .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")??;
    Ok(browser_instance_id)
}

fn sync_personal_surface(
    app: &AppHandle,
    context: BrowserContext,
    browser_instance_id: &str,
    command_id: &'static str,
) -> Result<(), &'static str> {
    let sync = CommandEnvelope::new(
        ipc::fresh_trace()?,
        command_id,
        BROWSER_SURFACE_SYNC_COMMAND,
        BrowserSurfaceSyncRequest {
            browser_instance_id: browser_instance_id.to_owned(),
            surface_session_id: "browser-real-e2e-session".to_owned(),
            bounds: BrowserSurfaceBounds {
                x: 0,
                y: 0,
                width: 640,
                height: 360,
            },
            opacity_percent: 100,
            visible: true,
            visible_regions: vec![BrowserSurfaceRegion {
                x: 0,
                y: 0,
                width: 640,
                height: 360,
            }],
        },
    )
    .map_err(|_| "browser_service.real_e2e_personal_browser_request_invalid")?;
    let synced = app
        .state::<DesktopBrowserState>()
        .handle_surface_sync(app, sync, Some(context), true)?;
    match synced.outcome {
        CommandOutcome::Succeeded { data } if data.attached && data.visible => Ok(()),
        _ => Err("browser_service.real_e2e_personal_browser_attach_failed"),
    }
}

async fn release_personal_surface(
    app: &AppHandle,
    browser_instance_id: &str,
) -> Result<(), &'static str> {
    let app_for_command = app.clone();
    let browser_instance_id = browser_instance_id.to_owned();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let result = app_for_command
            .state::<DesktopBrowserState>()
            .release_surface(&app_for_command, &browser_instance_id);
        let _ = sender.send(result);
    })
    .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")?;
    receiver
        .await
        .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")?
}

async fn run_core_steps(
    app: &AppHandle,
    fixture: &LoopbackFixture,
    surfaces_a: &BrowserAutomationSurfaces,
    surfaces_b: &BrowserAutomationSurfaces,
    roots: &GateRoots,
) -> Result<CoreEvidence, &'static str> {
    let set_url = fixture.url("/set-a")?;
    let check_url = fixture.url(PROFILE_CHECK_SAME_SURFACE)?;
    let reopen_url = fixture.url(PROFILE_CHECK_REOPEN)?;
    let fresh_url = fixture.url(PROFILE_CHECK_FRESH)?;
    let first_a = open_hidden(app, fixture, surfaces_a, &set_url).await?;
    let first_meta = wait_for_page(app, surfaces_a, &first_a, &set_url).await?;
    let observed = backend::observe(app, surfaces_a, &first_a, 32, 16_384)
        .await
        .map_err(|_| "browser_service.real_e2e_observe_failed")?;
    if observed.nodes.is_empty() || !observed.visible_text.contains("Profile A") {
        return Err("browser_service.real_e2e_observe_incomplete");
    }
    let found = backend::find(
        app,
        surfaces_a,
        &first_a,
        &first_meta.document_token,
        &BackendFindQuery {
            text: "Activate".to_owned(),
            semantic_role: Some("button".to_owned()),
            exact: true,
            maximum_matches: 2,
        },
    )
    .await
    .map_err(|_| "browser_service.real_e2e_find_failed")?;
    if found.element_ids.len() != 1 {
        return Err("browser_service.real_e2e_find_not_unique");
    }
    let action = backend::act(
        app,
        surfaces_a,
        &first_a,
        &first_meta.document_token,
        BackendAction::Click {
            element_id: found.element_ids[0].clone(),
        },
        || Ok(()),
    )
    .await
    .map_err(|_| "browser_service.real_e2e_click_failed")?;
    if !action.acted {
        return Err("browser_service.real_e2e_click_failed");
    }
    let after_click = backend::observe(app, surfaces_a, &first_a, 32, 16_384)
        .await
        .map_err(|_| "browser_service.real_e2e_observe_after_click_failed")?;
    let click_confirmed = after_click.visible_text.contains("Activated");
    if !click_confirmed {
        return Err("browser_service.real_e2e_click_not_confirmed");
    }
    let capture = backend::capture_viewport(
        app,
        surfaces_a,
        &first_a,
        &first_meta.document_token,
        &roots.capture_pending,
        || Ok(()),
    )
    .await
    .map_err(|_| "browser_service.real_e2e_capture_failed")?;
    let capture_byte_length = capture.png_bytes.len();
    let capture_digest = hex::encode(Sha256::digest(&capture.png_bytes));

    surfaces_a
        .navigate(app, &first_a, &check_url, fixture.grant(&check_url)?)
        .map_err(|_| "browser_service.real_e2e_navigation_failed")?;
    let same_instance = wait_for_page(app, surfaces_a, &first_a, &check_url).await?;
    let same_instance_observation =
        observe_document(app, surfaces_a, &first_a, &same_instance).await?;
    let cookie_a_same_instance = same_instance_observation.visible_text.contains("Profile A");
    profile_probe::report(surfaces_a.webview(app, &first_a), &roots.owner_a, &check_url, "before_close").await;
    if !cookie_a_same_instance {
        return Err("browser_service.real_e2e_profile_cookie_not_set");
    }
    close_one_and_wait(app, surfaces_a, &first_a).await?;

    let reopened_a = open_hidden(app, fixture, surfaces_a, &reopen_url).await?;
    let reopened_a_meta = wait_for_page(app, surfaces_a, &reopened_a, &reopen_url).await?;
    let reopened_a_observation =
        observe_document(app, surfaces_a, &reopened_a, &reopened_a_meta).await?;
    let cookie_a_reopened = reopened_a_observation.visible_text.contains("Profile A");
    profile_probe::report(surfaces_a.webview(app, &reopened_a), &roots.owner_a, &reopen_url, "reopened_a").await;
    close_one_and_wait(app, surfaces_a, &reopened_a).await?;

    let first_b = open_hidden(app, fixture, surfaces_b, &fresh_url).await?;
    let first_b_meta = wait_for_page(app, surfaces_b, &first_b, &fresh_url).await?;
    let first_b_observation = observe_document(app, surfaces_b, &first_b, &first_b_meta).await?;
    let cookie_b_fresh = first_b_observation.visible_text.contains("Fresh Profile")
        && !first_b_observation.visible_text.contains("Profile A");
    profile_probe::report(surfaces_b.webview(app, &first_b), &roots.owner_b, &fresh_url, "fresh_b").await;
    close_one_and_wait(app, surfaces_b, &first_b).await?;
    if !cookie_a_reopened {
        return Err("browser_service.real_e2e_profile_cookie_not_persistent");
    }
    if !cookie_b_fresh {
        return Err("browser_service.real_e2e_profile_cookie_leaked");
    }

    Ok(CoreEvidence {
        observed_nodes: observed.nodes.len(),
        find_matches: found.element_ids.len(),
        click_confirmed,
        cookie_a_same_instance,
        cookie_a_reopened,
        cookie_b_fresh,
        capture_digest,
        capture_byte_length,
    })
}

async fn open_hidden(
    app: &AppHandle,
    fixture: &LoopbackFixture,
    surfaces: &BrowserAutomationSurfaces,
    destination: &str,
) -> Result<String, &'static str> {
    // This fixture opens a lower-level hidden WebView for each of two
    // synthetic profile owners, not a caller of the authenticated Host API.
    let sessions = BrowserServiceSessions::new(ipc::random_hex(12)?)
        .map_err(|_| "browser_service.real_e2e_surface_open_failed")?;
    let issuer = BrowserServiceAdmissionIssuer::default();
    let claim = BrowserServiceCallerAuthorityRef {
        authority_namespace: "browser.real_e2e.surface".into(),
        subject_ref: "synthetic-profile".into(),
        correlation_ref: BrowserServiceOperationCorrelationRef::new("open-hidden")
            .map_err(|_| "browser_service.real_e2e_surface_open_failed")?,
        generation: BrowserServiceGeneration::new(1)
            .map_err(|_| "browser_service.real_e2e_surface_open_failed")?,
    };
    let authorization = issuer.issue(BrowserServiceAuthenticatedCaller::from_local_adapter(claim.clone())?,
        BrowserServiceCommandSlice::Open);
    let caller = issuer.admit(&authorization, &claim, BrowserServiceCommandSlice::Open)
        .map_err(|_| "browser_service.real_e2e_surface_open_failed")?;
    let now = ipc::unix_time_ms()?;
    let lease = sessions.acquire(&caller, now, 120_000)
        .map_err(|_| "browser_service.real_e2e_surface_open_failed")?.lease;
    let pending = sessions.reserve_page_open(&caller, &lease, now)
        .map_err(|_| "browser_service.real_e2e_surface_open_failed")?;
    let browser_instance_id = surfaces
        .open_scoped(app, destination, fixture.grant(destination)?, &caller, None, &pending, || {
            pending.require_active(&caller, ipc::unix_time_ms().map_err(NavigationError::Browser)?)
                .map_err(NavigationError::Session)
        })
        .await
        .map_err(|_| "browser_service.real_e2e_surface_open_failed")?;
    pending.bind_page(&caller, &browser_instance_id, ipc::unix_time_ms()?)
        .map_err(|_| "browser_service.real_e2e_surface_open_failed")?.finish();
    require_one_hidden_surface(surfaces.real_e2e_evidence(app)?)?;
    Ok(browser_instance_id)
}

fn require_one_hidden_surface(
    evidence: BrowserAutomationSurfaceEvidence,
) -> Result<(), &'static str> {
    if evidence.registered_count != 1
        || evidence.native_window_count != 1
        || !evidence.registry_matches_native
        || !evidence.all_hidden
        || !evidence.all_unfocused
    {
        return Err("browser_service.real_e2e_background_surface_invalid");
    }
    Ok(())
}

async fn wait_for_page(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    expected_url: &str,
) -> Result<BackendPageMeta, &'static str> {
    let deadline = Instant::now() + PAGE_READY_TIMEOUT;
    loop {
        if let Ok(meta) = backend::page_meta(app, surfaces, browser_instance_id).await
            && meta.ready
            && meta.url == expected_url
        {
            return Ok(meta);
        }
        if Instant::now() >= deadline {
            return Err("browser_service.real_e2e_page_ready_timeout");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn observe_document(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
    expected: &BackendPageMeta,
) -> Result<BackendObservation, &'static str> {
    let observation = backend::observe(app, surfaces, browser_instance_id, 32, 16_384)
        .await
        .map_err(|_| "browser_service.real_e2e_observe_failed")?;
    if observation.page.document_token != expected.document_token {
        return Err("browser_service.real_e2e_document_changed");
    }
    Ok(observation)
}

async fn close_one_and_wait(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
    browser_instance_id: &str,
) -> Result<(), &'static str> {
    let deadline = Instant::now() + SURFACE_CLOSE_TIMEOUT;
    loop {
        match surfaces.close(app, browser_instance_id) {
            Ok(()) => return Ok(()),
            Err("browser_service.surface_cleanup_required") => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err("browser_service.real_e2e_surface_cleanup_timeout");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn close_all_and_wait(
    app: &AppHandle,
    surfaces: [&BrowserAutomationSurfaces; 2],
) -> Result<(), &'static str> {
    // Request both owners' closes before waiting for the global window set.
    let mut first_error = None;
    for owner in surfaces {
        if let Err(error) = owner.close_all(app)
            && error != "browser_service.surface_cleanup_required"
        {
            first_error.get_or_insert(error);
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let deadline = Instant::now() + SURFACE_CLOSE_TIMEOUT;
    while BrowserAutomationSurfaces::real_e2e_automation_windows_pending(app) {
        if Instant::now() >= deadline {
            return Err("browser_service.real_e2e_surface_cleanup_timeout");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    // With no manager entries left, close_all only finalizes the requested
    // registry records; there is no second native close to post.
    for owner in surfaces {
        owner.close_all(app)?;
        if !owner.cleanup_complete()? {
            return Err("browser_service.real_e2e_surface_cleanup_incomplete");
        }
    }
    Ok(())
}

fn prepare_gate_roots(data_root: &Path) -> Result<GateRoots, &'static str> {
    let nonce = ipc::random_hex(8)?;
    let run_root = data_root
        .join("runtime_state")
        .join("browser-service-real-e2e")
        .join(format!("run-{nonce}"));
    let prepare_directory = |directory: &Path| {
        fs::create_dir_all(directory)
            .map_err(|_| "browser_service.real_e2e_gate_root_unavailable")?;
        let canonical = fs::canonicalize(directory)
            .map_err(|_| "browser_service.real_e2e_gate_root_unavailable")?;
        if !canonical.starts_with(data_root) {
            return Err("browser_service.real_e2e_gate_root_unavailable");
        }
        Ok(canonical)
    };
    let prepare_owner = |person_id: String| -> Result<BrowserContext, &'static str> {
        let identity_directory = prepare_directory(&run_root.join(&person_id))?;
        Ok(BrowserContext {
            person_id,
            device_id: "browser-service-real-e2e-device".to_owned(),
            identity_directory,
        })
    };
    Ok(GateRoots {
        owner_a: prepare_owner("a".repeat(64))?,
        owner_b: prepare_owner("b".repeat(64))?,
        capture_pending: prepare_directory(&run_root.join("capture-pending"))?,
    })
}

fn profile_entry_count(owner: &BrowserContext) -> Result<usize, &'static str> {
    fs::read_dir(owner.identity_directory.join("browser-module-v2/profile/EBWebView"))
        .map_err(|_| "browser_service.real_e2e_profile_unavailable")?
        .try_fold(0_usize, |count, entry| {
            entry
                .map(|_| count + 1)
                .map_err(|_| "browser_service.real_e2e_profile_unavailable")
        })
}
