use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL,
    MOD_OFFICIAL_REPOSITORY_ID, MOD_REPOSITORY_SCHEMA_VERSION, ModInstallHandbookListRequest,
    ModInstallHandbookListResult, ModInstallPlanDraft, ModInstallPlanDraftRequest,
    ModOfficialRepositoryHealthRequest, ModOfficialRepositoryHealthResult,
    ModOfficialRepositoryHealthState, ModPendingListRequest, ModPendingListResult,
    ModRepositoryDownloadRequest, ModRepositoryDownloadResult, ModRepositoryPackageListRequest,
    ModRepositoryPackageListResult,
};
use yichen_mod_store::PostgresModStore;

use crate::ipc;

pub const MOD_STORE_PENDING_LIST_COMMAND: &str = "mod_store.pending_list";
pub const MOD_STORE_HANDBOOK_LIST_COMMAND: &str = "mod_store.handbook_list";
pub const MOD_STORE_INSTALL_PLAN_DRAFT_COMMAND: &str = "mod_store.install_plan_draft";
pub const MOD_STORE_REPOSITORY_PACKAGE_LIST_COMMAND: &str = "mod_store.repository_package_list";
pub const MOD_STORE_REPOSITORY_PACKAGE_DOWNLOAD_COMMAND: &str =
    "mod_store.repository_package_download";
pub const MOD_STORE_OFFICIAL_REPOSITORY_HEALTH_COMMAND: &str =
    "mod_store.official_repository_health";
const OFFICIAL_HEALTH_TIMEOUT: Duration = Duration::from_millis(1_200);

pub fn pending_list(
    store: &PostgresModStore,
    request: CommandEnvelope<ModPendingListRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<ModPendingListResult>, &'static str> {
    let trace = validate_request(&request, MOD_STORE_PENDING_LIST_COMMAND)?;
    require_authenticated(authenticated)?;
    let result = store
        .list_pending()
        .map_err(|_| "mod_store.pending_list_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn handbook_list(
    store: &PostgresModStore,
    request: CommandEnvelope<ModInstallHandbookListRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<ModInstallHandbookListResult>, &'static str> {
    let trace = validate_request(&request, MOD_STORE_HANDBOOK_LIST_COMMAND)?;
    require_authenticated(authenticated)?;
    let result = store
        .list_handbooks()
        .map_err(|_| "mod_store.handbook_list_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn install_plan_draft(
    store: &PostgresModStore,
    request: CommandEnvelope<ModInstallPlanDraftRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<ModInstallPlanDraft>, &'static str> {
    let trace = validate_request(&request, MOD_STORE_INSTALL_PLAN_DRAFT_COMMAND)?;
    require_authenticated(authenticated)?;
    let result = store
        .install_plan_draft(&request.payload)
        .map_err(|_| "mod_store.install_plan_draft_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn repository_package_list(
    store: &PostgresModStore,
    request: CommandEnvelope<ModRepositoryPackageListRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<ModRepositoryPackageListResult>, &'static str> {
    let trace = validate_request(&request, MOD_STORE_REPOSITORY_PACKAGE_LIST_COMMAND)?;
    require_authenticated(authenticated)?;
    let result = store
        .list_repository_packages(&request.payload)
        .map_err(|_| "mod_store.repository_package_list_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn repository_package_download(
    store: &PostgresModStore,
    request: CommandEnvelope<ModRepositoryDownloadRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<ModRepositoryDownloadResult>, &'static str> {
    let trace = validate_request(&request, MOD_STORE_REPOSITORY_PACKAGE_DOWNLOAD_COMMAND)?;
    require_authenticated(authenticated)?;
    let pending_id = format!("pending.{}", ipc::random_hex(16)?);
    let zip_reference_id = format!("mod.zip.{}", ipc::random_hex(16)?);
    let result = store
        .download_repository_package(
            &request.payload,
            pending_id,
            zip_reference_id,
            ipc::unix_time_ms()?,
        )
        .map_err(|_| "mod_store.repository_package_download_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn official_repository_health(
    request: CommandEnvelope<ModOfficialRepositoryHealthRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<ModOfficialRepositoryHealthResult>, &'static str> {
    let trace = validate_request(&request, MOD_STORE_OFFICIAL_REPOSITORY_HEALTH_COMMAND)?;
    require_authenticated(authenticated)?;
    let result = check_official_repository_health()?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<yichen_contracts::TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn require_authenticated(authenticated: bool) -> Result<(), &'static str> {
    if authenticated {
        Ok(())
    } else {
        Err("identity.authentication_required")
    }
}

fn check_official_repository_health() -> Result<ModOfficialRepositoryHealthResult, &'static str> {
    let base_url = MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL.to_owned();
    let Some((host, port)) = official_repository_host_port(&base_url) else {
        return official_repository_health_result(
            base_url,
            ModOfficialRepositoryHealthState::Misconfigured,
            None,
            "mod_store.official_misconfigured",
        );
    };
    let now = ipc::unix_time_ms()?;
    let reachable = (host.as_str(), port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut addresses| addresses.next())
        .is_some_and(|address| {
            TcpStream::connect_timeout(&address, OFFICIAL_HEALTH_TIMEOUT).is_ok()
        });
    let (state, message_key) = if reachable {
        (
            ModOfficialRepositoryHealthState::Reachable,
            "mod_store.official_reachable",
        )
    } else {
        (
            ModOfficialRepositoryHealthState::Unreachable,
            "mod_store.official_unreachable",
        )
    };
    official_repository_health_result(base_url, state, Some(now), message_key)
}

fn official_repository_health_result(
    base_url: String,
    state: ModOfficialRepositoryHealthState,
    checked_at_unix_ms: Option<u64>,
    message_key: &str,
) -> Result<ModOfficialRepositoryHealthResult, &'static str> {
    let result = ModOfficialRepositoryHealthResult {
        schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
        repository_id: MOD_OFFICIAL_REPOSITORY_ID.to_owned(),
        base_url,
        state,
        checked_at_unix_ms,
        message_key: message_key.to_owned(),
    };
    result
        .validate()
        .map_err(|_| "mod_store.official_repository_health_invalid")?;
    Ok(result)
}

fn official_repository_host_port(base_url: &str) -> Option<(String, u16)> {
    let without_scheme = base_url.strip_prefix("https://")?;
    let authority = without_scheme.split('/').next()?;
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return None;
    }
    let mut parts = authority.split(':');
    let host = parts.next()?.to_owned();
    let port = parts
        .next()
        .map(str::parse::<u16>)
        .transpose()
        .ok()?
        .unwrap_or(443);
    if parts.next().is_some() || host.is_empty() {
        return None;
    }
    Some((host, port))
}
