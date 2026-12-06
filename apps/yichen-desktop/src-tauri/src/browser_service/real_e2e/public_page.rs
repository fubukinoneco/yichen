//! A real public read through the shared host. No model, worker approval, or OS click is synthesized.
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef, BrowserServicePageSnapshot};

use super::controlled::require_native_visibility;
use super::conversation::chat;
use crate::auth::DesktopIdentityState;
use crate::browser::surface_label;
use crate::browser_service::{
    BrowserServiceAuthenticatedCaller, BrowserServiceHost, BrowserServiceToolInvocation, ConversationBrowserScope, backend,
};
use crate::ipc;
use crate::mode::DesktopModeState;

const PROJECT: &str = "f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0";
const CONVERSATION: &str = "e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1";
const ORIGIN: &str = "https://example.com";
const DESTINATION: &str = "https://example.com/#yichen-fixture-public-page";
const BODY_MARKER: &str = "documentation examples";
const INVALID: &str = "browser_service.real_e2e_public_handoff_invalid";

fn caller(scope: &ConversationBrowserScope, operation: &str) -> Result<BrowserServiceAuthenticatedCaller, &'static str> {
    BrowserServiceAuthenticatedCaller::from_conversation_adapter(scope.clone(),
        BrowserServiceOperationCorrelationRef::new(operation).map_err(|_| INVALID)?)
}

async fn tool(app: &AppHandle, scope: &ConversationBrowserScope, handler: &str, args: Value) -> Result<Value, &'static str> {
    let operation = format!("fixture-{}", handler.rsplit('.').next().ok_or(INVALID)?);
    let output = app.state::<BrowserServiceHost>().invoke_standard_tool(app,
        &app.state::<DesktopIdentityState>(), &app.state::<DesktopModeState>(), caller(scope, &operation)?,
        BrowserServiceToolInvocation { handler_ref: handler.to_owned(), arguments: args,
            trace: ipc::fresh_trace()?, command_id: operation, idempotency_key: Some(ipc::random_hex(16)?) },
    ).await?;
    let outcome = &output.response["outcome"];
    let disposition = &outcome["data"]["context"]["disposition"];
    if outcome["status"] != "succeeded" || disposition != "succeeded" {
        eprintln!("[browser-real-e2e] {handler}: disposition={disposition} code={}", outcome["error"]["code"]);
        return Err("browser_service.real_e2e_public_tool_failed");
    }
    eprintln!("[browser-real-e2e] {handler}: succeeded");
    Ok(outcome["data"].clone())
}

fn one_id(list: &Value) -> Result<&str, &'static str> {
    match list.as_array().map(Vec::as_slice) {
        Some([id]) => id.as_str().ok_or(INVALID),
        _ => Err(INVALID),
    }
}

pub(super) async fn run(app: &AppHandle, data_root: &Path) -> Result<Value, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let authenticated = identity.authenticated_interconnect_scope()?.ok_or(INVALID)?;
    let scope = ConversationBrowserScope::from_authenticated(&authenticated, PROJECT, CONVERSATION, 1)?;
    let host = app.state::<BrowserServiceHost>();
    let runtime = host.current_runtime(&identity, &app.state::<DesktopModeState>()).map_err(|_| INVALID)?;
    let target = json!({"authority":"workbench","project_id":PROJECT,"conversation_id":CONVERSATION,"owner_epoch":1});
    let shell = chat(app, json!({"action":"open"})).await?;
    let page_id = shell["page_id"].as_str().ok_or(INVALID)?;
    let cmd = |action: Value| json!({"action":"page","payload":{"page_id":page_id,"action":action}});
    let list = || cmd(json!({"action":"public_page_offers","payload":target}));
    let snapshot = || cmd(json!({"action":"snapshot"}));

    let exercise = async {
        let acquired = tool(app, &scope, "browser_service.acquire", json!({"intent":"visual_verification"})).await?;
        let lease: BrowserServiceLeaseRef = serde_json::from_value(acquired["lease"]["lease"].clone()).map_err(|_| INVALID)?;
        let opened = tool(app, &scope, "browser_service.open", json!({"lease":lease,"destination":DESTINATION})).await?;
        let page: BrowserServicePageSnapshot = serde_json::from_value(opened["page"].clone()).map_err(|_| INVALID)?;
        let source = chat(app, snapshot()).await?;
        let source_id = one_id(&source["tool_page_ids"])?;
        let source_dom = backend::observe(app, &runtime.surfaces, source_id, 24, 4096).await.map_err(|_| INVALID)?;
        if !page.ready || page.title != "Example Domain" || source_dom.page.url != DESTINATION
            || !source_dom.visible_text.contains(BODY_MARKER) || chat(app, list()).await?["offers"] != json!([]) {
            return Err("browser_service.real_e2e_public_source_not_confirmed");
        }
        let offer = host.offer_conversation_tool_page(app, caller(&scope, "fixture-public-offer")?,
            &lease, &page.page, page.document_generation.get(), || scope.check_live(&identity)).await?;
        let pending = chat(app, list()).await?;
        let before_click = chat(app, snapshot()).await?;
        if pending["offers"] != json!([{"id":offer.id,"origin":ORIGIN}])
            || before_click.get("retained_page_ids").is_some()
        { return Err("browser_service.real_e2e_public_offer_not_pending"); }
        eprintln!("[browser-real-e2e] public-page: source ready, offer pending, user view not created");
        let released = tool(app, &scope, "browser_service.release", json!({"lease":lease,"reason":"caller_finished"})).await?;
        if released["cleanup"]["closed_pages"] != json!([page.page])
            || app.get_webview(&surface_label(source_id)).is_some()
            || chat(app, list()).await?["offers"] != pending["offers"]
        { return Err("browser_service.real_e2e_public_offer_lost_on_release"); }

        // Use the same native command as the local user control, not an ordinary tab or tool lease.
        let open = || cmd(json!({"action":"open_public_page_offer","payload":{"target":target,"intent_id":offer.id}}));
        let kept = chat(app, open()).await?;
        let id = one_id(&kept["retained_page_ids"])?;
        let instance = kept["snapshot"]["instances"].as_array().and_then(|items|
            items.iter().find(|item| item["browser_instance_id"].as_str() == Some(id))).ok_or(INVALID)?;
        if kept["created_id"] != id || id == source_id || kept.get("tool_page_ids").is_some() {
            return Err("browser_service.real_e2e_public_user_instance_wrong");
        }
        if instance["title"] != "example.com" || instance["current_url"] != ORIGIN
            || instance["last_successful_url"].as_str().is_some_and(|value| value != ORIGIN)
            || kept.to_string().contains("#yichen-fixture") {
            return Err("browser_service.real_e2e_public_projection_not_origin_only");
        }
        if chat(app, list()).await?["offers"] != json!([]) { return Err("browser_service.real_e2e_public_offer_still_listed"); }
        if chat(app, open()).await != Err("browser_service.conversation_offer_unavailable") {
            return Err("browser_service.real_e2e_public_offer_replay_not_refused");
        }
        let native = app.get_webview(&surface_label(id)).ok_or(INVALID)?;
        chat(app, cmd(json!({"action":"sync_surface","payload":{
            "browser_instance_id":id,"surface_session_id":"fixture-public-handoff-surface",
            "bounds":{"x":32,"y":32,"width":640,"height":360},"opacity_percent":100,
            "visible":true,"visible_regions":[{"x":0,"y":0,"width":640,"height":360}]
        }}))).await?;
        require_native_visibility(&native, "public-page-attached", true).await?;
        // WebView2 can confirm the child HWND before the newly shown document has painted text.
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut probes = 0;
        let (observation, exact_document, expected_text) = loop {
            let observed = backend::observe(app, &runtime.surfaces, id, 24, 4096).await.map_err(|_| INVALID)?;
            let controller_matches = native.url().map_err(|_| INVALID)?.as_str() == DESTINATION;
            let dom_matches = observed.page.url == DESTINATION;
            let title_matches = observed.page.title == "Example Domain";
            let text_matches = observed.visible_text.contains(BODY_MARKER);
            let exact = controller_matches && dom_matches;
            probes += 1;
            let settled = exact && title_matches && text_matches;
            if probes == 1 || settled || Instant::now() >= deadline {
                eprintln!("[browser-real-e2e] public-page: probe={probes} controller_url={controller_matches} dom_url={dom_matches} title={title_matches} body_marker={text_matches} text_bytes={} dom_ready={}", observed.visible_text.len(), observed.page.ready);
            }
            if settled || Instant::now() >= deadline { break (observed, exact, title_matches && text_matches); }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        if !exact_document { return Err("browser_service.real_e2e_public_user_destination_wrong"); }
        let visible = chat(app, snapshot()).await?;
        let displayed = visible["snapshot"]["instances"].as_array().and_then(|items|
            items.iter().find(|item| item["browser_instance_id"].as_str() == Some(id))).ok_or(INVALID)?;
        if displayed["current_url"] != ORIGIN || displayed["last_successful_url"] != ORIGIN
            || displayed["title"] != "example.com" || visible.to_string().contains("#yichen-fixture") {
            return Err("browser_service.real_e2e_public_visible_projection_not_origin_only");
        }
        let capture = backend::capture_viewport(app, &runtime.surfaces, id, &observation.page.document_token,
            data_root, || Ok(())).await.map_err(|_| "browser_service.real_e2e_public_capture_failed")?;
        let png = image::load_from_memory_with_format(&capture.png_bytes, image::ImageFormat::Png)
            .map_err(|_| INVALID)?.to_rgba8();
        let first = png.get_pixel_checked(0, 0).ok_or(INVALID)?;
        if !png.pixels().any(|pixel| pixel != first) { return Err("browser_service.real_e2e_public_capture_blank"); }
        let evidence_path = data_root.parent().ok_or(INVALID)?.join("public-page-user-view.png");
        std::fs::File::create_new(evidence_path).and_then(|mut file| file.write_all(&capture.png_bytes))
            .map_err(|_| "browser_service.real_e2e_public_capture_write_failed")?;
        if !expected_text { return Err("browser_service.real_e2e_public_user_content_wrong"); }
        chat(app, cmd(json!({"action":"close_tab","payload":{"browser_instance_id":id}}))).await?;
        if app.get_webview(&surface_label(id)).is_some() || chat(app, snapshot()).await?["used"] != 0 {
            return Err("browser_service.real_e2e_public_cleanup_unconfirmed");
        }
        Ok(json!({"schema_version":2,"scenario":"public-page-native-handoff","status":"passed",
            "site_origin":ORIGIN,"source":"authenticated_fixture_workbench_scope","presenter":"shared_native_browser_service",
            "user_action":"native_chat_command","source_lease_released_before_open":true,"offer_consumed_once":true,
            "origin_only_projection":true,"exact_destination_and_title_observed":true,"source_and_user_body_marker_matched":true,
            "native_controller_visible":true,"content_probes":probes,
            "png_sha256":format!("{:x}",Sha256::digest(&capture.png_bytes)),"width":png.width(),"height":png.height(),
            "runtime_version":app.state::<crate::webview2::SelectedRuntime>().version,"views_closed":true,
            "model_called":false,"sidecar_approval_exercised":false,"physical_click":false,"beichen_worker_exercised":false}))
    }.await;
    let closed = chat(app, cmd(json!({"action":"close_page"}))).await;
    let retired = crate::browser_service::close_conversation_browser(app, &authenticated, PROJECT, CONVERSATION, 1).await;
    let receipt = exercise?;
    closed?;
    retired?;
    Ok(receipt)
}
