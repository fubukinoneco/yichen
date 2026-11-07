mod continuation;
mod dispatch;
mod support;
mod userdata;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_llm_workbench::DesktopComponentLlmWorkbenchState;
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::workbench_assets::DesktopWorkbenchAssetState;

use super::MemberComponentDataStores;

pub(crate) use continuation::PreparedRemoteComponentAssetContinuation;
pub(crate) use dispatch::PreparedRemoteComponentStandardToolCall;
pub(super) use dispatch::RemoteComponentStandardToolOperation;
pub(crate) use support::{RemoteComponentClientFileBindings, RemoteComponentClientMediaBindings, RemoteComponentFrontendBindings};
pub(crate) use userdata::{
    PreparedRemoteComponentUserDataBulkCall, PreparedRemoteComponentUserDataContinuation,
};
pub(super) use userdata::{RemoteComponentUserDataObservation, phase_outcome};

pub(super) enum PreparedRemoteComponentContinuation<'a> {
    Asset(PreparedRemoteComponentAssetContinuation<'a>),
    UserData(PreparedRemoteComponentUserDataContinuation<'a>),
}

pub(super) enum RemoteComponentAdapterOutcome {
    Complete(serde_json::Value),
    RetryableNoDispatch,
}
pub(super) use support::{author_is_projection_candidate, network_registry};

pub(crate) struct RemoteComponentWorkbenchPorts<'a> {
    pub(crate) workbench: &'a DesktopLlmWorkbenchState,
    pub(crate) assets: &'a DesktopWorkbenchAssetState,
    pub(crate) component_workbench: &'a DesktopComponentLlmWorkbenchState,
}

/// Borrowed first-party ports from the already authenticated publication source.
/// None is an unavailable port, not permission to use the owner's local tools.
pub(crate) struct RemoteComponentStandardToolContext<'a> {
    pub(crate) identity: &'a DesktopIdentityState,
    pub(crate) captured_host: &'a AuthenticatedInterconnectScope,
    pub(crate) member_data: Option<&'a MemberComponentDataStores<'a>>,
    pub(crate) workbench: Option<&'a RemoteComponentWorkbenchPorts<'a>>,
    pub(crate) frontend: Option<&'a RemoteComponentFrontendBindings>,
    pub(crate) client_files: Option<&'a RemoteComponentClientFileBindings>,
    pub(crate) client_media: Option<&'a RemoteComponentClientMediaBindings>,
    pub(crate) file_assets: Option<&'a tauri::AppHandle>,
    pub(crate) user_data_bulk: Option<&'a tauri::AppHandle>,
    pub(crate) server_session: Option<&'a yichen_contracts::ServerSessionEstablished>,
    pub(crate) transfer_runtime:
        Option<&'a std::sync::Arc<crate::interconnect_runtime::HostTransferRuntime>>,
}

impl RemoteComponentStandardToolContext<'_> {
    pub(super) fn verify_source(&self) -> Result<(), &'static str> {
        self.identity.check_interconnect_scope(self.captured_host)
    }
}
