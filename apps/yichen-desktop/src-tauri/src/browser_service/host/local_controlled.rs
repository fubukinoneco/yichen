use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserCloseRequest, BrowserRuntimeSnapshot, BrowserServiceCloseResult,
    BrowserServiceDisposition, BrowserServiceOperationCorrelationRef, BrowserServicePageLoadState,
    BrowserSnapshotRequest, CommandEnvelope, CommandOutcome, CommandResponseEnvelope,
};

use super::{BrowserServiceAuthenticatedCaller, BrowserServiceHost, DesktopIdentityState, DesktopModeState};
use crate::browser::{BROWSER_END_CONTROLLED_INSTANCE_COMMAND, BROWSER_SNAPSHOT_COMMAND, DesktopBrowserState, authenticated_browser_context, is_beichen_browser_instance_id};
use crate::browser_service::BrowserServiceToolInvocation;

impl BrowserServiceHost {
    pub(crate) async fn end_local_controlled_instance(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        request: CommandEnvelope<BrowserCloseRequest>,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        request.validate().map_err(|_| "browser.request_invalid")?;
        request.payload.validate().map_err(|_| "browser.request_invalid")?;
        if request.command != BROWSER_END_CONTROLLED_INSTANCE_COMMAND
            || !is_beichen_browser_instance_id(&request.payload.browser_instance_id)
        {
            return Err("browser.controlled_instance_invalid");
        }
        let runtime = self.management_runtime(identity, mode)?;
        self.ensure_cleanup_worker(app, &runtime);
        let operation_key = format!("{:x}", Sha256::digest(format!(
            "local-end:{}:{}", request.command_id, request.payload.browser_instance_id,
        ).as_bytes()));
        let operation = BrowserServiceOperationCorrelationRef::new(format!("local-end-{}", &operation_key[..32]))
            .map_err(|_| "browser.request_invalid")?;
        let target = runtime.sessions.local_controlled_page(&request.payload.browser_instance_id, operation)
            .map_err(|_| "browser.controlled_binding_unavailable")?;
        if let Some(target) = target {
            let caller = BrowserServiceAuthenticatedCaller::from_local_adapter(target.caller)?;
            let output = self.invoke_standard_tool(app, identity, mode, caller, BrowserServiceToolInvocation {
                handler_ref: "browser_service.close".to_owned(),
                arguments: serde_json::json!({"lease": target.lease, "page": target.page}),
                trace: request.trace.clone(),
                command_id: format!("local-end-{}", &operation_key[..32]),
                idempotency_key: Some(operation_key[..32].to_owned()),
            }).await?;
            let response: CommandResponseEnvelope<BrowserServiceCloseResult> = serde_json::from_value(output.response)
                .map_err(|_| "browser.controlled_close_receipt_invalid")?;
            let CommandOutcome::Succeeded { data } = response.outcome else {
                return Err("browser.controlled_instance_end_failed");
            };
            if data.context.disposition != BrowserServiceDisposition::Succeeded
                || data.context.validate().is_err()
                || !data.page.as_ref().is_some_and(|page| page.page == target.page && page.load_state == BrowserServicePageLoadState::Closed)
            {
                return Err("browser.controlled_instance_end_failed");
            }
        } else if runtime.surfaces.contains(&request.payload.browser_instance_id)? {
            // An open or cleanup is still binding/settling. Do not invent a
            // shadow release or close another page in its lease.
            return Err("browser.controlled_instance_not_ready");
        }
        let snapshot_request = CommandEnvelope::new(request.trace, request.command_id, BROWSER_SNAPSHOT_COMMAND, BrowserSnapshotRequest {})
            .map_err(|_| "browser.request_invalid")?;
        app.state::<DesktopBrowserState>().handle_snapshot(
            snapshot_request, authenticated_browser_context(identity)?, mode.personal_browser_available()?,
        )
    }
}
