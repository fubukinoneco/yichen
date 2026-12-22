use tauri::{Manager, State, WebviewWindow};

use super::{
    super::{ShellState, check_window},
    ViewLayout,
};
use crate::{
    SourceSelection,
    component_projection::{OpenRequest, ProjectionDescriptor},
};

#[tauri::command]
pub(crate) async fn client_component_open(
    app: tauri::AppHandle,
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
    request: OpenRequest,
    layout: ViewLayout,
) -> Result<ProjectionDescriptor, String> {
    check_window(&window)?;
    layout.validate()?;
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, state, selection, request);
        Err("component.platform_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let catalog = super::catalog(&app)?;
        let mut work = state
            .components
            .begin_open(&selection, request, catalog.clone())
            .map_err(super::public_error)?;
        let (work, port) = tauri::async_runtime::spawn_blocking(move || {
            let result = work.execute();
            (work, result)
        })
        .await
        .map_err(|_| "component.port_unavailable")?;
        let port = match port {
            Ok(port) => port,
            Err(error) => {
                let id = work.id().to_owned();
                drop(work);
                let _ = state.components.retire(&id);
                super::close_after_drop(&app, vec![id]);
                return Err(super::public_error(error));
            }
        };
        let port_id = port.id.clone();
        let assets = match super::assets(&app, &catalog, &port) {
            Ok(assets) => assets,
            Err(error) => {
                port.retire();
                drop(work);
                let components = state.components.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    components.close_retired(&[port_id])
                })
                .await;
                return Err(error);
            }
        };
        #[cfg(windows)]
        let (preparation, mut prepared) = super::preparation::channel_for_view();
        let (sender, mut receiver) = tauri::async_runtime::channel(1);
        let owner = app.clone();
        app.run_on_main_thread(move || {
            let result = match port.try_current() {
                Ok(true) => owner
                    .get_webview_window("main")
                    .ok_or_else(|| "client.untrusted_window".to_owned())
                    .and_then(|parent| {
                        check_window(&parent)?;
                        #[cfg(windows)]
                        super::platform::create(
                            &owner,
                            &parent,
                            port.clone(),
                            assets,
                            layout,
                            preparation,
                        )?;
                        #[cfg(target_os = "macos")]
                        super::platform::create(&owner, &parent, port.clone(), assets, layout)?;
                        work.ui_created();
                        Ok(port.descriptor())
                    }),
                Ok(false) => Err("remote.request_context_changed".into()),
                Err(error) => Err(error.to_owned()),
            };
            if result.is_err() {
                port.retire();
            }
            // Finish real construction before a receiver may start the original Close.
            drop(work);
            let _ = sender.try_send(result);
        })
        .map_err(|_| "component.port_unavailable".to_owned())?;
        let outcome = receiver
            .recv()
            .await
            .ok_or_else(|| "component.port_unavailable".to_owned())?;
        #[cfg(windows)]
        let mut outcome = match outcome {
            Ok(descriptor) => prepared.wait().await.map(|()| descriptor),
            Err(error) => Err(error),
        };
        if outcome.is_err() {
            #[cfg(windows)]
            let allow_host_close;
            #[cfg(target_os = "macos")]
            let allow_host_close = true;
            #[cfg(windows)]
            {
                prepared.retire();
                if state.components.retire(&port_id).is_err() {
                    state.client.core.diagnostics.record(
                        crate::FeedbackStage::Component,
                        Err("component.view_cleanup_pending"),
                        0,
                    );
                }
                let drop_owner = app.clone();
                let drop_id = port_id.clone();
                let (dropped, mut dropped_receiver) = tauri::async_runtime::channel(1);
                let queued = app.run_on_main_thread(move || {
                    let result = super::drop_retired_on_ui(&drop_owner, vec![drop_id]);
                    let _ = dropped.try_send(result);
                });
                let drop_confirmed =
                    queued.is_ok() && matches!(dropped_receiver.recv().await, Some(Ok(())));
                allow_host_close = prepared.allows_original_construction_close(drop_confirmed);
                if !allow_host_close {
                    state.client.core.diagnostics.record(
                        crate::FeedbackStage::Component,
                        Err("component.view_cleanup_pending"),
                        0,
                    );
                    outcome = Err("component.view_cleanup_pending".into());
                }
            }
            if allow_host_close {
                let components = state.components.clone();
                let closed = tauri::async_runtime::spawn_blocking(move || {
                    components.close_retired(&[port_id])
                })
                .await;
                if !matches!(closed, Ok(Ok(()))) {
                    state.client.core.diagnostics.record(
                        crate::FeedbackStage::Component,
                        Err("component.view_cleanup_pending"),
                        0,
                    );
                    #[cfg(windows)]
                    {
                        outcome = Err("component.view_cleanup_pending".into());
                    }
                }
            }
        }
        outcome
    }
}

#[tauri::command]
pub(crate) async fn client_component_layout(
    app: tauri::AppHandle,
    window: WebviewWindow,
    state: State<'_, ShellState>,
    port_id: String,
    layout: ViewLayout,
) -> Result<(), String> {
    check_window(&window)?;
    layout.validate()?;
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, state, port_id);
        Err("component.platform_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let work = state.client.try_admit().map_err(str::to_owned)?;
        let port = state.components.get(&port_id).map_err(str::to_owned)?;
        let (sender, mut receiver) = tauri::async_runtime::channel(1);
        app.run_on_main_thread(move || {
            let _work = work;
            let _ = sender.try_send(super::platform::layout(&port, layout));
        })
        .map_err(|_| "component.port_unavailable")?;
        receiver
            .recv()
            .await
            .ok_or_else(|| "component.port_unavailable".to_owned())?
    }
}

#[tauri::command]
pub(crate) async fn client_component_detach(
    app: tauri::AppHandle,
    window: WebviewWindow,
    state: State<'_, ShellState>,
    port_id: String,
) -> Result<(), String> {
    check_window(&window)?;
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, state, port_id);
        Err("component.platform_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        // A detached view is retired; accepted Host work retains its original owner.
        state.components.retire(&port_id).map_err(str::to_owned)?;
        let work = state.client.try_admit().map_err(str::to_owned)?;
        let (sender, mut receiver) = tauri::async_runtime::channel(1);
        let owner = app.clone();
        let close_id = port_id.clone();
        app.run_on_main_thread(move || {
            let _work = work;
            let _ = sender.try_send(super::drop_retired_on_ui(&owner, vec![port_id]));
        })
        .map_err(|_| "component.port_unavailable")?;
        receiver
            .recv()
            .await
            .ok_or_else(|| "component.port_unavailable".to_owned())??;
        let components = state.components.clone();
        tauri::async_runtime::spawn_blocking(move || components.close_retired(&[close_id]))
            .await
            .map_err(|_| "component.port_unavailable".to_owned())?
            .map_err(super::public_error)
    }
}
