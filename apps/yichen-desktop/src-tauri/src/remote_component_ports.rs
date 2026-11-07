//! Composition of existing ports for one captured Host publication source.
use tauri::{AppHandle, Manager};
use yichen_contracts::YichenToolExecutionMode;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::remote_component_instances::{
    MemberComponentDataStores, RemoteComponentClientFileBindings, RemoteComponentClientMediaBindings,
    RemoteComponentFrontendBindings, RemoteComponentStandardToolContext,
    RemoteComponentWorkbenchPorts,
};

pub(crate) fn with_captured_ports<T>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    run: impl FnOnce(&RemoteComponentStandardToolContext<'_>) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    compose_captured_ports(app, scope, None, None, run)
}

pub(crate) fn with_captured_ports_for_session<T>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    established: &yichen_contracts::ServerSessionEstablished,
    transfer_runtime: Option<&std::sync::Arc<crate::interconnect_runtime::HostTransferRuntime>>,
    run: impl FnOnce(&RemoteComponentStandardToolContext<'_>) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    compose_captured_ports(app, scope, Some(established), transfer_runtime, run)
}

fn compose_captured_ports<T>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    server_session: Option<&yichen_contracts::ServerSessionEstablished>,
    transfer_runtime: Option<&std::sync::Arc<crate::interconnect_runtime::HostTransferRuntime>>,
    run: impl FnOnce(&RemoteComponentStandardToolContext<'_>) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let user_data = app.try_state::<crate::component_user_data::DesktopComponentUserDataState>();
    let annotations = app.try_state::<crate::annotation_store::DesktopAnnotationStoreState>();
    let data = user_data.as_ref().zip(annotations.as_ref()).map(|(user_data, annotations)| {
        MemberComponentDataStores { user_data, annotations }
    });
    let workbench = app.try_state::<crate::llm_workbench::DesktopLlmWorkbenchState>();
    let assets = app.try_state::<crate::workbench_assets::DesktopWorkbenchAssetState>();
    let component_workbench = app.try_state::<crate::component_llm_workbench::DesktopComponentLlmWorkbenchState>();
    let workbench = workbench.as_ref().zip(assets.as_ref()).zip(component_workbench.as_ref())
        .map(|((workbench, assets), component_workbench)| RemoteComponentWorkbenchPorts {
            workbench, assets, component_workbench,
        });
    // The author entry binds these pure callbacks per method, including the
    // pure handlers in mixed packages. Native methods still need concrete ports.
    let frontend_ids = yichen_standard_tools::standard_tool_packages().into_iter()
        .flat_map(|package| package.tools.into_iter()
            .filter(|tool| tool.execution_mode == YichenToolExecutionMode::FrontendOnly)
            .map(|tool| tool.tool_id)).collect::<Vec<_>>();
    let frontend = RemoteComponentFrontendBindings::from_bound_registered_tool_ids(&frontend_ids)?;
    let client_files = if cfg!(windows) {
        Some(RemoteComponentClientFileBindings::from_bound_registered_tool_ids(
            &yichen_standard_tools::component_local_file_tool_ids().iter().map(|id| (*id).to_owned()).collect::<Vec<_>>(),
        )?)
    } else { None };
    let client_media = if cfg!(windows) {
        Some(RemoteComponentClientMediaBindings::from_bound_registered_tool_ids(
            &yichen_standard_tools::component_local_media_tool_ids().iter()
                .map(|id| (*id).to_owned()).collect::<Vec<_>>(),
        )?)
    } else { None };
    let file_assets_bound = cfg!(windows)
        && app.try_state::<crate::local_file_runtime::DesktopLocalFilesState>().is_some()
        && app.try_state::<crate::interconnect_runtime::DesktopTransferHostState>().is_some()
        && assets.is_some();
    let user_data_bulk_bound = cfg!(windows) && user_data.is_some()
        && app.try_state::<crate::local_file_runtime::DesktopLocalFilesState>().is_some()
        && app.try_state::<crate::interconnect_runtime::DesktopTransferHostState>().is_some();
    let context = RemoteComponentStandardToolContext {
        identity: &identity, captured_host: scope, member_data: data.as_ref(),
        workbench: workbench.as_ref(), frontend: Some(&frontend),
        client_files: client_files.as_ref(), client_media: client_media.as_ref(),
        file_assets: file_assets_bound.then_some(app),
        user_data_bulk: user_data_bulk_bound.then_some(app), server_session, transfer_runtime,
    };
    // Each typed consumer preserves its own post-effect fence/unknown contract.
    run(&context)
}
