use std::{borrow::Cow, cell::RefCell, collections::BTreeMap, sync::Arc};

use serde_json::json;
use wry::{
    WebContext, WebView, WebViewBuilder, WebViewBuilderExtDarwin,
    dpi::{LogicalPosition, LogicalSize},
};

#[path = "macos_policy.rs"]
mod policy;

use super::{RendererAssets, ViewLayout};
use crate::component_projection::{AdmittedRequest, PortLease};
use policy::{AssetRoute, CSP, InitialNavigation, URL, asset_route, drop_native_resources};

const HTML: &[u8] = b"<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><link rel=\"stylesheet\" href=\"/author.css\"></head><body><div id=\"root\"></div><script src=\"/author.js\"></script></body></html>";

thread_local! { static VIEWS: RefCell<BTreeMap<String, RawView>> = RefCell::new(BTreeMap::new()); }

struct RawView {
    port: Arc<PortLease>,
    view: Option<WebView>,
    context: Option<WebContext>,
}

impl Drop for RawView {
    fn drop(&mut self) {
        self.port.retire();
        // Wry Drop removes the WK subview and handlers; context must outlive that call.
        drop_native_resources(&mut self.view, &mut self.context);
    }
}

fn bounds(layout: ViewLayout) -> wry::Rect {
    wry::Rect {
        position: LogicalPosition::new(layout.x, layout.y).into(),
        size: LogicalSize::new(layout.width, layout.height).into(),
    }
}

pub(super) fn create(
    app: &tauri::AppHandle,
    parent: &tauri::WebviewWindow,
    port: Arc<PortLease>,
    assets: RendererAssets,
    layout: ViewLayout,
) -> Result<(), String> {
    super::check_ui_thread()?;
    if !port.try_current().map_err(str::to_owned)? {
        return Err("remote.request_context_changed".into());
    }
    if VIEWS.with(|views| views.borrow().contains_key(&port.id)) {
        return Err("component.port_unavailable".into());
    }
    let mut child = RawView {
        port: port.clone(),
        view: None,
        // On macOS this is protocol bookkeeping, not a persistent-profile boundary.
        context: Some(WebContext::new(None)),
    };
    let bootstrap = json!({"componentId":port.instance.component_id,"instanceId":port.instance.instance_id,
        "workspaceId":port.instance.workspace_id,"rendererId":assets.renderer.renderer_id,
        "viewportStyleId":port.binding.viewport_style_id,"portId":port.id,
        "canonicalFileMediaSeed":port.canonical_file_media_seed});
    let script = assets.script;
    let style = assets.style;
    let captured = port.clone();
    let ui = app.clone();
    let navigation_port = port.clone();
    let process_port = port.clone();
    let media_port = port.clone();
    let navigation = InitialNavigation::new();
    let context = child.context.as_mut().ok_or("component.port_unavailable")?;
    let view = WebViewBuilder::new_with_web_context(context)
        // Fixed Wry 0.55.1 creates a fresh WKWebsiteDataStore::nonPersistentDataStore.
        // Never supply an existing WK configuration, which bypasses that choice.
        .with_incognito(true)
        .with_url(URL)
        .with_visible(layout.visible)
        .with_bounds(bounds(layout))
        .with_devtools(false)
        .with_allow_link_preview(false)
        .with_initialization_script(format!("Object.defineProperty(window,'__YICHEN_COMPONENT_BOOTSTRAP__',{{value:Object.freeze({bootstrap}),writable:false,configurable:false}});Object.defineProperty(window,'__YICHEN_COMPONENT_VISIBLE__',{{value:{},writable:false,configurable:false}});",layout.visible))
        .with_custom_protocol("component".into(), move |_, request| {
            let uri = request.uri();
            let route = asset_route(
                request.method().as_str(),
                uri.scheme_str(),
                uri.authority().map(|value| value.as_str()),
                uri.path(),
                uri.query(),
                request.body().is_empty(),
            );
            let (status, mime, body): (_, _, Cow<'static, [u8]>) = match route {
                Some(AssetRoute::Document) => (200, "text/html; charset=utf-8", Cow::Borrowed(HTML)),
                Some(AssetRoute::Script) => (200, "text/javascript; charset=utf-8", Cow::Owned(script.clone())),
                Some(AssetRoute::Style) => (200, "text/css; charset=utf-8", Cow::Owned(style.clone())),
                None => (403, "text/plain", Cow::Borrowed(b"")),
            };
            wry::http::Response::builder()
                .status(status)
                .header("Content-Type", mime)
                .header("Content-Security-Policy", CSP)
                .header("X-Content-Type-Options", "nosniff")
                .header("Cache-Control", "no-store")
                .body(body)
                .expect("fixed component response headers")
        })
        .with_asynchronous_custom_protocol("yichen-media".into(), move |_, request, responder| {
            match media_port.media_sources.admit_protocol(media_port.clone(), &request) {
                Ok(read) => { tauri::async_runtime::spawn_blocking(move || read.respond(responder)); }
                Err(response) => responder.respond(response),
            }
        })
        .with_ipc_handler(move |request| {
            // Only the captured native lease admits work; child URI and supplied scope do not.
            match captured.admit(request.body()) {
                Ok(admitted) => dispatch(ui.clone(), admitted),
                Err(error) => reject_inline(&captured, request.body(), error),
            }
        })
        .with_navigation_handler(move |url| {
            let allowed = navigation.allows(&url);
            if !allowed {
                navigation_port.retire();
            }
            allowed
        })
        .with_on_web_content_process_terminate_handler(move || process_port.retire())
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        // WK may reach this only after a response; CSP sandbox is a separate engine-level guard.
        .with_download_started_handler(|_, _| false)
        .build_as_child(parent)
        .map_err(|_| "component.view_create_failed")?;
    child.view = Some(view);
    if !port.try_current().map_err(str::to_owned)? {
        return Err("remote.request_context_changed".into());
    }
    VIEWS.with(|views| {
        views.borrow_mut().insert(port.id.clone(), child);
    });
    Ok(())
}

fn dispatch(app: tauri::AppHandle, mut admitted: AdmittedRequest) {
    tauri::async_runtime::spawn_blocking(move || {
        let result = super::execute_admitted(&app, &mut admitted).map_err(super::public_error);
        let envelope = match result {
            Ok(value) => json!({"request_id":admitted.request.request_id,"ok":true,"value":value}),
            Err(error) => {
                json!({"request_id":admitted.request.request_id,"ok":false,"error":error})
            }
        };
        let _ = app.run_on_main_thread(move || {
            send(&admitted.port, envelope);
            // Retain the original native permit until this terminal reply is sent or discarded.
            drop(admitted);
        });
    });
}

fn reject_inline(port: &Arc<PortLease>, body: &str, error: &'static str) {
    if let Ok(request) = crate::component_projection::parse_author_request(body) {
        // An unadmitted request is never queued, and malformed request IDs are never reflected.
        send(port, json!({"request_id":request,"ok":false,"error":error}));
    }
}

fn send(port: &Arc<PortLease>, mut envelope: serde_json::Value) {
    if super::check_ui_thread().is_err() {
        return;
    }
    match port.try_current() {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) if port.locally_live() => {
            if envelope["ok"] == true {
                envelope = json!({"request_id":envelope["request_id"],"ok":false,"error":"remote.mutation_outcome_unknown"});
            }
        }
        Err(_) => return,
    }
    VIEWS.with(|views| {
        let views = views.borrow();
        if let Some(child) = views.get(&port.id)
            && Arc::ptr_eq(&child.port, port)
            && let Some(view) = &child.view
        {
            let _ =
                view.evaluate_script(&format!("window.__YICHEN_COMPONENT_REPLY__?.({envelope});"));
        }
    });
}

pub(super) fn layout(port: &Arc<PortLease>, layout: ViewLayout) -> Result<(), String> {
    super::check_ui_thread()?;
    if !port.try_current().map_err(str::to_owned)? {
        return Err("remote.request_context_changed".into());
    }
    VIEWS.with(|views| {
        let views = views.borrow();
        let child = views
            .get(&port.id)
            .filter(|child| Arc::ptr_eq(&child.port, port))
            .ok_or("component.port_unavailable")?;
        let view = child.view.as_ref().ok_or("component.port_unavailable")?;
        view.set_bounds(bounds(layout))
            .map_err(|_| "component.view_layout_invalid")?;
        view.evaluate_script(&format!(
            "window.__YICHEN_COMPONENT_VISIBILITY__?.({});",
            layout.visible
        ))
        .map_err(|_| "component.view_layout_invalid")?;
        view.set_visible(layout.visible)
            .map_err(|_| "component.view_layout_invalid")?;
        Ok(())
    })
}

pub(super) fn drop_one(id: &str) -> Result<(), String> {
    super::check_ui_thread()?;
    let removed = VIEWS.with(|views| views.borrow_mut().remove(id));
    drop(removed);
    Ok(())
}

pub(super) fn drop_all() -> Result<(), String> {
    super::check_ui_thread()?;
    let removed = VIEWS.with(|views| std::mem::take(&mut *views.borrow_mut()));
    drop(removed);
    Ok(())
}
