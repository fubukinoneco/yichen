//! Real isolated WebView proof. Scope issuance here is fixture-only; the
//! production Workbench pipe and approval owner have separate tests.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserServiceOperationCorrelationRef, CommandEnvelope, CommandOutcome,
};

use super::controlled::require_native_visibility;
use super::loopback::LoopbackFixture;
use crate::auth::DesktopIdentityState;
use crate::browser::chat_scoped::{ChatBrowserRequest, chat_browser_action};
use crate::browser::surface_label;
use crate::browser_service::{
    BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice, BrowserServiceHost,
    BrowserServiceToolInvocation, ConversationBrowserScope, close_conversation_browser,
    backend, navigation,
};
use crate::ipc;
use crate::mode::DesktopModeState;

const PROJECT_ID: &str = "f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0";
const CONVERSATION_ID: &str = "e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1";

pub(super) async fn chat(app: &AppHandle, payload: Value) -> Result<Value, &'static str> {
    let request = serde_json::from_value::<ChatBrowserRequest>(payload)
        .map_err(|_| "browser_service.real_e2e_chat_payload_invalid")?;
    let envelope = CommandEnvelope::new(
        ipc::fresh_trace()?, ipc::random_hex(16)?, "browser.chat_action", request,
    ).map_err(|_| "browser_service.real_e2e_chat_payload_invalid")?;
    let main = app.get_webview("main").ok_or("browser_service.real_e2e_chat_parent_unavailable")?;
    let response = chat_browser_action(app.clone(), main, envelope).await?;
    let CommandOutcome::Succeeded { data } = response.outcome else {
        return Err("browser_service.real_e2e_chat_command_failed");
    };
    serde_json::to_value(data).map_err(|_| "browser_service.real_e2e_chat_response_invalid")
}

pub(super) async fn run(app: &AppHandle, fixture: &LoopbackFixture) -> Result<Value, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let authenticated = identity.authenticated_interconnect_scope()?
        .ok_or("browser_service.real_e2e_chat_identity_required")?;
    let mode = app.state::<DesktopModeState>();
    let host = app.state::<BrowserServiceHost>();
    let scope = ConversationBrowserScope::from_authenticated(&authenticated, PROJECT_ID, CONVERSATION_ID, 1)?;
    let runtime = host.current_runtime(&identity, &mode)
        .map_err(|_| "browser_service.real_e2e_chat_runtime_unavailable")?;
    let caller = |operation| BrowserServiceAuthenticatedCaller::from_conversation_adapter(
        scope.clone(), BrowserServiceOperationCorrelationRef::new(operation)
            .map_err(|_| "browser_service.real_e2e_chat_operation_invalid")?,
    );
    let open_caller = caller("e2e-conversation-open")?;
    let claim = open_caller.claim().clone();
    let grant = runtime.admission.issue(open_caller, BrowserServiceCommandSlice::Open);
    let admitted = runtime.admission.admit(&grant, &claim, BrowserServiceCommandSlice::Open)
        .map_err(|_| "browser_service.real_e2e_chat_admission_failed")?;
    let lease = navigation::acquire(&runtime.surfaces, &runtime.sessions,
        &admitted, ipc::unix_time_ms()?, 120_000)
        .map_err(|_| "browser_service.real_e2e_chat_acquire_failed")?.lease;

    let exercise = async {
        let cancelled = AtomicBool::new(false);
        let url = fixture.url("/controlled")?;
        let page = navigation::open(
            navigation::NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies,
                Duration::from_secs(10), &cancelled),
            &admitted, &lease, &url, fixture.grant(&url)?,
        ).await.map_err(|_| "browser_service.real_e2e_chat_open_failed")?;
        let id = &page.browser_instance_id;
        let native = app.get_webview(&surface_label(id)).ok_or("browser_service.real_e2e_chat_page_missing")?;
        require_native_visibility(&native, "conversation-open-hidden", false).await?;

        let opened = chat(app, json!({"action":"open"})).await?;
        let page_id = opened["page_id"].as_str().ok_or("browser_service.real_e2e_chat_view_missing")?;
        let page_command = |action| json!({"action":"page","payload":{"page_id":page_id,"action":action}});
        let view = chat(app, page_command(json!({"action":"snapshot"}))).await?;
        let instances = view["snapshot"]["instances"].as_array().ok_or("browser_service.real_e2e_chat_view_missing")?;
        if view["view_keys"][id].as_str() != Some(scope.view_key().as_str())
            || !instances.iter().any(|item| item["browser_instance_id"].as_str() == Some(id))
        {
            return Err("browser_service.real_e2e_chat_wrong_projection");
        }
        chat(app, page_command(json!({"action":"sync_surface","payload":{
            "browser_instance_id":id, "surface_session_id":"fixture-conversation-presentation",
            "bounds":{"x":32,"y":32,"width":640,"height":360}, "opacity_percent":100,
            "visible":true, "visible_regions":[{"x":0,"y":0,"width":640,"height":360}]
        }}))).await?;
        require_native_visibility(&native, "conversation-view-attached", true).await?;

        let capture = host.invoke_standard_tool(app, &identity, &mode, caller("e2e-conversation-capture")?,
            BrowserServiceToolInvocation {
                handler_ref: "browser_service.capture".to_owned(),
                arguments: json!({"lease":lease,"page":page.page,"area":{"kind":"viewport"}}),
                trace: ipc::fresh_trace()?, command_id: "e2e-conversation-capture".to_owned(),
                idempotency_key: Some(ipc::random_hex(16)?),
            }).await?;
        let [artifact] = capture.artifacts.as_slice() else {
            return Err("browser_service.real_e2e_chat_capture_missing");
        };
        let decoded = image::load_from_memory_with_format(&artifact.bytes, image::ImageFormat::Png)
            .map_err(|_| "browser_service.real_e2e_chat_capture_invalid")?.to_rgba8();
        let first = decoded.get_pixel_checked(0, 0).ok_or("browser_service.real_e2e_chat_capture_blank")?;
        if artifact.media_type != "image/png" || !decoded.pixels().any(|pixel| pixel != first) {
            return Err("browser_service.real_e2e_chat_capture_blank");
        }
        host.acknowledge_standard_tool_artifacts(&identity, &mode, capture.operation,
            std::slice::from_ref(&artifact.receipt))?;
        // Deliberately no ReleaseSurface: ClosePage must hide the exact
        // native view and leave the same live document available to tools.
        chat(app, page_command(json!({"action":"close_page"}))).await?;
        require_native_visibility(&native, "conversation-view-detached", false).await?;
        let hidden = backend::page_meta(app, &runtime.surfaces, id).await
            .map_err(|_| "browser_service.real_e2e_chat_background_read_failed")?;
        if hidden.document_token != page.meta.document_token {
            return Err("browser_service.real_e2e_chat_document_replaced");
        }
        Ok(json!({"same_document_after_close_view":true,"background_read":true,
                  "png_sha256":format!("{:x}",Sha256::digest(&artifact.bytes)),
                  "png_bytes":artifact.bytes.len(),"width":decoded.width(),"height":decoded.height()}))
    }.await;
    let released = close_conversation_browser(app, &authenticated, PROJECT_ID, CONVERSATION_ID, 1).await;
    let mut evidence = exercise?;
    if released? != 1 || !runtime.surfaces.conversation_surface_ids(&scope)?.is_empty() {
        return Err("browser_service.real_e2e_chat_cleanup_unconfirmed");
    }
    evidence["status"] = json!("passed");
    Ok(evidence)
}
