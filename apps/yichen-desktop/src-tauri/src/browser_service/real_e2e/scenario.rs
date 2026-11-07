use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserCreateRequest, BrowserSurfaceBounds, BrowserSurfaceRegion, BrowserSurfaceSyncRequest,
    CommandEnvelope, CommandOutcome,
};

use super::loopback::LoopbackFixture;
use crate::browser::{
    BROWSER_CREATE_COMMAND, BROWSER_SURFACE_SYNC_COMMAND, BrowserContext, DesktopBrowserState,
};
use crate::browser_service::backend::{
    self, BackendAction, BackendFindQuery, BackendObservation, BackendPageMeta,
};
use crate::browser_service::surface::{
    BrowserAutomationSurfaceEvidence, BrowserAutomationSurfaces,
};
use crate::ipc;

const PAGE_READY_TIMEOUT: Duration = Duration::from_secs(10);
const SURFACE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

struct GateRoots {
    profile_a: PathBuf,
    profile_b: PathBuf,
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
) -> Result<Value, &'static str> {
    let roots = prepare_gate_roots(data_root)?;
    let surfaces_a = BrowserAutomationSurfaces::new(roots.profile_a.clone());
    let surfaces_b = BrowserAutomationSurfaces::new(roots.profile_b.clone());

    let cross_entry =
        run_personal_to_service_profile(app, fixture, &roots.profile_a, &surfaces_a).await;
    let primary = run_core_steps(
        app,
        fixture,
        &surfaces_a,
        &surfaces_b,
        &roots.capture_pending,
    )
    .await;
    let cleanup_a = close_all_and_wait(app, &surfaces_a).await;
    let cleanup_b = close_all_and_wait(app, &surfaces_b).await;
    let evidence = match (cross_entry, primary, cleanup_a, cleanup_b) {
        (Ok(true), Ok(evidence), Ok(()), Ok(())) => evidence,
        (_, _, Err(error), _) | (_, _, _, Err(error)) => return Err(error),
        (Err(error), _, Ok(()), Ok(())) | (_, Err(error), Ok(()), Ok(())) => {
            return Err(error);
        }
        (Ok(false), Ok(_), Ok(()), Ok(())) => {
            return Err("browser_service.real_e2e_cross_entry_cookie_missing");
        }
    };
    let profile_a_entries = directory_entry_count(&roots.profile_a)?;
    let profile_b_entries = directory_entry_count(&roots.profile_b)?;
    if profile_a_entries == 0 || profile_b_entries == 0 {
        return Err("browser_service.real_e2e_profile_not_materialized");
    }
    let controlled = super::controlled::run(app, fixture, data_root).await?;

    Ok(json!({
        "schema_version": 2,
        "status": "passed",
        "scope": "browser_service_webview_surface_micro_gate",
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
            "cookie_a_same_instance": evidence.cookie_a_same_instance,
            "cookie_a_reopened_same_process": evidence.cookie_a_reopened,
            "cookie_b_fresh": evidence.cookie_b_fresh
        },
        "identity_profile_reuse": {
            "personal_browser_to_browser_service_cookie": true
        },
        "controlled_instance_projection": controlled,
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
    profile_directory: &Path,
    service_surfaces: &BrowserAutomationSurfaces,
) -> Result<bool, &'static str> {
    let set_url = fixture.url("/set-a")?;
    let check_url = fixture.url("/check")?;
    let context = BrowserContext {
        person_id: "browser-service-real-e2e".to_owned(),
        device_id: "browser-service-real-e2e-device".to_owned(),
        profile_directory: profile_directory.to_path_buf(),
    };
    let browser_instance_id = open_personal_surface(app, &context, &set_url).await?;

    let deadline = Instant::now() + PAGE_READY_TIMEOUT;
    let ready = loop {
        if app
            .state::<DesktopBrowserState>()
            .real_e2e_navigation_finished(&context, &browser_instance_id, &set_url)?
        {
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err("browser_service.real_e2e_personal_browser_ready_timeout");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    let release = release_personal_surface(app, &browser_instance_id).await;
    ready?;
    release?;

    let service_id = open_hidden(app, fixture, service_surfaces, &check_url).await?;
    let meta = wait_for_page(app, service_surfaces, &service_id, &check_url).await?;
    let observation = observe_document(app, service_surfaces, &service_id, &meta).await?;
    let shared = observation.visible_text.contains("Profile A");
    close_one_and_wait(app, service_surfaces, &service_id).await?;
    Ok(shared)
}

async fn open_personal_surface(
    app: &AppHandle,
    context: &BrowserContext,
    initial_url: &str,
) -> Result<String, &'static str> {
    let app_for_command = app.clone();
    let context = context.clone();
    let initial_url = initial_url.to_owned();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let result = (|| {
            let create = CommandEnvelope::new(
                ipc::fresh_trace()?,
                "browser-real-e2e-create",
                BROWSER_CREATE_COMMAND,
                BrowserCreateRequest {
                    initial_url: Some(initial_url),
                },
            )
            .map_err(|_| "browser_service.real_e2e_personal_browser_request_invalid")?;
            let created = app_for_command
                .state::<DesktopBrowserState>()
                .handle_create(create, Some(context.clone()), true)?;
            let CommandOutcome::Succeeded { data } = created.outcome else {
                return Err("browser_service.real_e2e_personal_browser_create_failed");
            };
            let browser_instance_id = data
                .instances
                .last()
                .map(|instance| instance.browser_instance_id.clone())
                .ok_or("browser_service.real_e2e_personal_browser_create_failed")?;
            let sync = CommandEnvelope::new(
                ipc::fresh_trace()?,
                "browser-real-e2e-surface",
                BROWSER_SURFACE_SYNC_COMMAND,
                BrowserSurfaceSyncRequest {
                    browser_instance_id: browser_instance_id.clone(),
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
            app_for_command
                .state::<DesktopBrowserState>()
                .handle_surface_sync(&app_for_command, sync, Some(context), true)?;
            Ok(browser_instance_id)
        })();
        let _ = sender.send(result);
    })
    .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")?;
    receiver
        .await
        .map_err(|_| "browser_service.real_e2e_personal_browser_dispatch_failed")?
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
    capture_pending: &Path,
) -> Result<CoreEvidence, &'static str> {
    let set_url = fixture.url("/set-a")?;
    let check_url = fixture.url("/check")?;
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
        capture_pending,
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
    if !cookie_a_same_instance {
        return Err("browser_service.real_e2e_profile_cookie_not_set");
    }
    close_one_and_wait(app, surfaces_a, &first_a).await?;

    let reopened_a = open_hidden(app, fixture, surfaces_a, &check_url).await?;
    let reopened_a_meta = wait_for_page(app, surfaces_a, &reopened_a, &check_url).await?;
    let reopened_a_observation =
        observe_document(app, surfaces_a, &reopened_a, &reopened_a_meta).await?;
    let cookie_a_reopened = reopened_a_observation.visible_text.contains("Profile A");
    if !cookie_a_reopened {
        return Err("browser_service.real_e2e_profile_cookie_not_persistent");
    }
    close_one_and_wait(app, surfaces_a, &reopened_a).await?;

    let first_b = open_hidden(app, fixture, surfaces_b, &check_url).await?;
    let first_b_meta = wait_for_page(app, surfaces_b, &first_b, &check_url).await?;
    let first_b_observation = observe_document(app, surfaces_b, &first_b, &first_b_meta).await?;
    let cookie_b_fresh = first_b_observation.visible_text.contains("Fresh Profile")
        && !first_b_observation.visible_text.contains("Profile A");
    if !cookie_b_fresh {
        return Err("browser_service.real_e2e_profile_cookie_leaked");
    }
    close_one_and_wait(app, surfaces_b, &first_b).await?;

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
    let browser_instance_id = surfaces
        .open(app, destination, fixture.grant(destination)?, false)
        .await
        .map_err(|error| error.error)?;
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
    surfaces: &BrowserAutomationSurfaces,
) -> Result<(), &'static str> {
    wait_for_no_surfaces(app, surfaces).await
}

async fn wait_for_no_surfaces(
    app: &AppHandle,
    surfaces: &BrowserAutomationSurfaces,
) -> Result<(), &'static str> {
    let deadline = Instant::now() + SURFACE_CLOSE_TIMEOUT;
    loop {
        match surfaces.close_all(app) {
            Ok(()) | Err("browser_service.surface_cleanup_required") => {}
            Err(error) => return Err(error),
        }
        let evidence = surfaces.real_e2e_evidence(app)?;
        if evidence.registered_count == 0
            && evidence.native_window_count == 0
            && evidence.registry_matches_native
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("browser_service.real_e2e_surface_cleanup_timeout");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn prepare_gate_roots(data_root: &Path) -> Result<GateRoots, &'static str> {
    let nonce = ipc::random_hex(8)?;
    let run_root = data_root
        .join("runtime_state")
        .join("browser-service-real-e2e")
        .join(format!("run-{nonce}"));
    let profile_a = run_root.join("profile-a").join("browser-profile");
    let profile_b = run_root.join("profile-b").join("browser-profile");
    let capture_pending = run_root.join("capture-pending");
    for directory in [&profile_a, &profile_b, &capture_pending] {
        fs::create_dir_all(directory)
            .map_err(|_| "browser_service.real_e2e_gate_root_unavailable")?;
        let canonical = fs::canonicalize(directory)
            .map_err(|_| "browser_service.real_e2e_gate_root_unavailable")?;
        if !canonical.starts_with(data_root) {
            return Err("browser_service.real_e2e_gate_root_unavailable");
        }
    }
    Ok(GateRoots {
        profile_a,
        profile_b,
        capture_pending,
    })
}

fn directory_entry_count(directory: &Path) -> Result<usize, &'static str> {
    fs::read_dir(directory)
        .map_err(|_| "browser_service.real_e2e_profile_unavailable")?
        .try_fold(0_usize, |count, entry| {
            entry
                .map(|_| count + 1)
                .map_err(|_| "browser_service.real_e2e_profile_unavailable")
        })
}
