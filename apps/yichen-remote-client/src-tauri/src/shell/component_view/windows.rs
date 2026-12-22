use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use serde_json::json;
use tauri::Manager;
use yichen_component_realm::{
    RealmAssets, RealmCallbacks, RealmLayout, RealmPreparationState, ScopedMediaHandler,
    WindowsRealm,
};

use super::{RendererAssets, ViewLayout};
use crate::component_projection::{AdmittedRequest, PortLease};

thread_local! { static VIEWS: RefCell<BTreeMap<String, RawView>> = RefCell::new(BTreeMap::new()); }

struct RawView {
    port: Arc<PortLease>,
    view: WindowsRealm,
}

impl Drop for RawView {
    fn drop(&mut self) {
        self.port.retire();
    }
}

fn realm_layout(layout: ViewLayout) -> RealmLayout {
    RealmLayout {
        x: layout.x,
        y: layout.y,
        width: layout.width,
        height: layout.height,
        visible: layout.visible,
    }
}

pub(super) fn create(
    app: &tauri::AppHandle,
    parent: &tauri::WebviewWindow,
    port: Arc<PortLease>,
    assets: RendererAssets,
    layout: ViewLayout,
    preparation: super::preparation::PreparationSignal,
) -> Result<(), String> {
    super::check_ui_thread()?;
    if !port.try_current().map_err(str::to_owned)? {
        return Err("remote.request_context_changed".into());
    }
    if VIEWS.with(|views| views.borrow().contains_key(&port.id)) {
        return Err("component.port_unavailable".into());
    }
    let bootstrap = json!({"componentId":port.instance.component_id,"instanceId":port.instance.instance_id,
        "workspaceId":port.instance.workspace_id,"rendererId":assets.renderer.renderer_id,
        "viewportStyleId":port.binding.viewport_style_id,"portId":port.id,
        "canonicalFileMediaSeed":port.canonical_file_media_seed});
    let realm_assets = RealmAssets::new(
        Arc::from(assets.script),
        Arc::from(assets.style),
        BTreeMap::new(),
    )
    .map_err(|_| "component.local_catalog_invalid")?;
    let captured = port.clone();
    let ui = app.clone();
    let current_port = port.clone();
    let reply_port = port.clone();
    let retirement_port = port.clone();
    let media_port = port.clone();
    let current_preparation = preparation.clone();
    let author_preparation = preparation.clone();
    let callbacks = RealmCallbacks::new(
        move || {
            if !current_preparation.allows_current() {
                return Ok(false);
            }
            current_port.try_current()
        },
        // `send` performs the original source qualification and Unknown mapping
        // immediately before this same-thread display lookup.
        move || Ok(reply_port.locally_live()),
        move |body| match captured.admit(body) {
            Ok(admitted) => dispatch(ui.clone(), admitted),
            Err(error) => reject_inline(&captured, body, error),
        },
        move |_| retirement_port.retire(),
    )
    .with_prepared_callback(move |state| match state {
        RealmPreparationState::Ready => preparation.ready(),
        RealmPreparationState::Failed => preparation.failed(),
        RealmPreparationState::Pending => {}
    })
    .with_author_load_started_callback(move || author_preparation.author_load_started());
    let media = ScopedMediaHandler::new(move |request, responder| {
        match media_port
            .media_sources
            .admit_protocol(media_port.clone(), &request)
        {
            Ok(read) => {
                tauri::async_runtime::spawn_blocking(move || read.respond(responder));
            }
            Err(response) => responder.respond(response),
        }
    });
    let webview_runtime = app.try_state::<crate::shell::webview_runtime::SelectedRuntime>()
        .ok_or("component.view_create_failed")?;
    let view = WindowsRealm::create(
        parent,
        port.profile_root(),
        webview_runtime.bundled_runtime(),
        realm_assets,
        bootstrap,
        realm_layout(layout),
        None,
        callbacks,
        Some(media),
    )
    .map_err(|_| "component.view_create_failed")?;
    match port.try_current() {
        Ok(true) => {}
        Ok(false) => {
            drop(view);
            return Err("remote.request_context_changed".into());
        }
        Err(error) => {
            drop(view);
            return Err(error.to_owned());
        }
    }
    VIEWS.with(|views| {
        views
            .borrow_mut()
            .insert(port.id.clone(), RawView { port, view });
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
            // Admission owns the original native8 permit until the reply is physically dequeued or discarded.
            drop(admitted);
        });
    });
}

fn reject_inline(port: &Arc<PortLease>, body: &str, error: &'static str) {
    // Never enqueue an unadmitted message. Malformed IDs are deliberately not reflected.
    if let Ok(request) = crate::component_projection::parse_author_request(body) {
        send(port, json!({"request_id":request,"ok":false,"error":error}));
    }
}

fn send(port: &Arc<PortLease>, mut envelope: serde_json::Value) {
    match port.try_current() {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) if port.locally_live() => {
            // Never expose result data without current source qualification. Busy is not lease revocation.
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
        {
            let _ = child.view.post_json(&envelope);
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
        child
            .view
            .layout(realm_layout(layout), None)
            .map_err(|_| "component.view_layout_invalid")?;
        Ok(())
    })
}

pub(super) fn drop_one(id: &str) {
    let removed = VIEWS.with(|views| views.borrow_mut().remove(id));
    drop(removed);
}
pub(super) fn drop_all() {
    let removed = VIEWS.with(|views| std::mem::take(&mut *views.borrow_mut()));
    drop(removed);
}
