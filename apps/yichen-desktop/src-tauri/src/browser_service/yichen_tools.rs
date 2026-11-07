use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserServiceArtifactKind, BrowserServiceCallerAuthorityRef, BrowserServiceDisposition,
    BrowserServiceGeneration, BrowserServiceOperationCorrelationRef, BrowserServiceResultContext,
    ConfirmationRisk, ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability, SafeValue,
    TraceContext, YichenToolCallStatus, YichenToolConfirmationPolicy, YichenToolDefinition,
    YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage,
    YichenToolSideEffect, YichenToolWorkspaceScope,
};
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};
use yichen_transfer::ConversationAttachmentStore;

use crate::auth::DesktopIdentityState;
use crate::mode::DesktopModeState;

use super::{
    BrowserServiceAuthenticatedCaller, BrowserServiceHost, BrowserServiceMaterializedArtifact,
    BrowserServiceToolInvocation,
};

pub(crate) const BROWSER_PROVIDER_MODULE: &str = "module.browser";

#[derive(Deserialize)]
struct BrowserPackageManifest {
    package_id: String,
    package_version: u64,
    tools: Vec<BrowserManifestTool>,
}

#[derive(Deserialize)]
struct BrowserManifestTool {
    name: String,
    version: String,
    description: String,
    argument_schema: Value,
    handler_ref: String,
    timeout_ms: u32,
    max_result_bytes: u32,
    max_calls_per_step: u16,
}

pub(crate) fn yichen_tool_package() -> Result<YichenToolPackage, &'static str> {
    let manifest: BrowserPackageManifest = serde_json::from_str(include_str!(
        "../../../../../tool_packages/browser.service/manifest.json"
    ))
    .map_err(|_| "browser_service.manifest_invalid")?;
    let package_version = format!("{}.0.0", manifest.package_version);
    let mut tools = manifest
        .tools
        .into_iter()
        .map(|tool| manifest_tool_definition(&manifest.package_id, tool))
        .collect::<Result<Vec<_>, _>>()?;
    tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    let package = YichenToolPackage {
        package_id: manifest.package_id,
        version: package_version,
        display_name: "浏览器服务".to_owned(),
        summary: "使用当前身份的浏览器会话打开、读取和操作网页；工具通过搜索、描述、调用逐步披露。"
            .to_owned(),
        manual_ref: "manual.browser_service".to_owned(),
        provider_module: BROWSER_PROVIDER_MODULE.to_owned(),
        tools,
    };
    package
        .validate()
        .map_err(|_| "browser_service.yichen_tool_package_invalid")?;
    Ok(package)
}

fn manifest_tool_definition(
    package_id: &str,
    tool: BrowserManifestTool,
) -> Result<YichenToolDefinition, &'static str> {
    let (side_effect, risk) = tool_effect(&tool.handler_ref);
    Ok(YichenToolDefinition {
        tool_id: format!("{package_id}.{}", tool.name),
        package_id: package_id.to_owned(),
        version: normalize_tool_version(&tool.version)?,
        display_name: tool.name.replace('_', " "),
        summary: tool.description,
        input_schema: object_schema(tool.argument_schema)?,
        output_schema: json!({"type": "object"}),
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk,
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: Vec::new(),
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: tool.timeout_ms,
            max_result_bytes: tool.max_result_bytes,
            max_concurrency: tool.max_calls_per_step,
        }),
        manual_ref: "manual.browser_service".to_owned(),
        provider_module: BROWSER_PROVIDER_MODULE.to_owned(),
    })
}

fn object_schema(mut schema: Value) -> Result<Value, &'static str> {
    let object = schema
        .as_object_mut()
        .ok_or("browser_service.manifest_invalid")?;
    object
        .entry("type".to_owned())
        .or_insert_with(|| Value::String("object".to_owned()));
    Ok(schema)
}

fn normalize_tool_version(version: &str) -> Result<String, &'static str> {
    let mut parts = version.split('.');
    let major = parts.next().ok_or("browser_service.manifest_invalid")?;
    let minor = parts.next().ok_or("browser_service.manifest_invalid")?;
    if parts.next().is_some() || major.parse::<u64>().is_err() || minor.parse::<u64>().is_err() {
        return Err("browser_service.manifest_invalid");
    }
    Ok(format!("{major}.{minor}.0"))
}

fn tool_effect(handler_ref: &str) -> (YichenToolSideEffect, ConfirmationRisk) {
    if matches!(
        handler_ref,
        "browser_service.open"
            | "browser_service.act"
            | "browser_service.navigate"
            | "browser_service.refresh"
            | "browser_service.extract"
    ) {
        return (
            YichenToolSideEffect::External,
            ConfirmationRisk::Consequential,
        );
    }
    if matches!(
        handler_ref,
        "browser_service.acquire"
            | "browser_service.release"
            | "browser_service.cancel"
            | "browser_service.close"
    ) {
        return (YichenToolSideEffect::Write, ConfirmationRisk::Consequential);
    }
    (YichenToolSideEffect::Read, ConfirmationRisk::Routine)
}

type BrowserYichenToolHandlerRegistration = (String, Box<dyn YichenToolHandler>);

pub(crate) fn yichen_tool_handlers(
    app: Arc<Mutex<Option<AppHandle>>>,
) -> Result<Vec<BrowserYichenToolHandlerRegistration>, &'static str> {
    let manifest: BrowserPackageManifest = serde_json::from_str(include_str!(
        "../../../../../tool_packages/browser.service/manifest.json"
    ))
    .map_err(|_| "browser_service.manifest_invalid")?;
    Ok(manifest
        .tools
        .into_iter()
        .map(|tool| {
            (
                format!("{}.{}", manifest.package_id, tool.name),
                Box::new(BrowserYichenToolHandler {
                    app: Arc::clone(&app),
                    handler_ref: tool.handler_ref,
                    max_result_bytes: tool.max_result_bytes,
                }) as Box<dyn YichenToolHandler>,
            )
        })
        .collect())
}

struct BrowserYichenToolHandler {
    app: Arc<Mutex<Option<AppHandle>>>,
    handler_ref: String,
    max_result_bytes: u32,
}

impl YichenToolHandler for BrowserYichenToolHandler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        match self.execute_inner(context, arguments) {
            Ok(value) => browser_tool_outcome(value, context, &self.handler_ref, arguments),
            Err(code) => browser_tool_failure(code, context, &self.handler_ref, arguments),
        }
    }
}

fn browser_tool_outcome(
    value: Value,
    context: &YichenToolExecutionContext,
    handler_ref: &str,
    arguments: &Value,
) -> YichenToolHandlerOutcome {
    let invalid = || {
        browser_tool_failure(
            "browser_service.tool_response_invalid",
            context,
            handler_ref,
            arguments,
        )
    };
    match value["outcome"]["status"].as_str() {
        Some("failed") => {
            let Ok(mut error) =
                serde_json::from_value::<ErrorEnvelope>(value["outcome"]["error"].clone())
            else {
                return invalid();
            };
            if error.validate().is_err() || error.trace_id != context.trace_id {
                return invalid();
            }
            add_browser_recovery(&mut error, context, handler_ref, arguments);
            YichenToolHandlerOutcome::Failed {
                status: YichenToolCallStatus::Failed,
                error,
            }
        }
        Some("succeeded") => {
            let Ok(result) = serde_json::from_value::<BrowserServiceResultContext>(
                value["outcome"]["data"]["context"].clone(),
            ) else {
                return invalid();
            };
            if result.validate().is_err() {
                return invalid();
            }
            if result.disposition == BrowserServiceDisposition::Succeeded {
                return YichenToolHandlerOutcome::Succeeded(value);
            }
            let code = disposition_error_code(result.disposition);
            let mut error = browser_error(code, context, handler_ref, arguments);
            error.safe_params.insert(
                "browser_disposition".to_owned(),
                SafeValue::String(code.trim_start_matches("browser_service.").to_owned()),
            );
            error.safe_params.insert(
                "outcome_known".to_owned(),
                SafeValue::Boolean(result.outcome_known),
            );
            if let Some(receipt) = result.receipt_ref {
                error.safe_params.insert(
                    "receipt_ref".to_owned(),
                    SafeValue::String(receipt.as_str().to_owned()),
                );
            }
            if let Some(artifact_ref) = result.artifact_refs.first() {
                error.safe_params.insert(
                    "artifact_ref".to_owned(),
                    SafeValue::String(artifact_ref.as_str().to_owned()),
                );
                error.safe_params.insert(
                    "artifact_count".to_owned(),
                    SafeValue::Integer(result.artifact_refs.len() as i64),
                );
            }
            YichenToolHandlerOutcome::Failed {
                status: match result.disposition {
                    BrowserServiceDisposition::Cancelled => YichenToolCallStatus::Cancelled,
                    BrowserServiceDisposition::TimedOut => YichenToolCallStatus::TimedOut,
                    BrowserServiceDisposition::OutcomeUnknown => YichenToolCallStatus::Uncertain,
                    _ => YichenToolCallStatus::Failed,
                },
                error,
            }
        }
        _ => invalid(),
    }
}

fn disposition_error_code(disposition: BrowserServiceDisposition) -> &'static str {
    match disposition {
        BrowserServiceDisposition::Succeeded => "browser_service.tool_response_invalid",
        BrowserServiceDisposition::AuthenticationRequired => {
            "browser_service.authentication_required"
        }
        BrowserServiceDisposition::UserAuthorizationRequired => {
            "browser_service.user_authorization_required"
        }
        BrowserServiceDisposition::AccessChallenge => "browser_service.access_challenge",
        BrowserServiceDisposition::AutomationProhibited => "browser_service.automation_prohibited",
        BrowserServiceDisposition::RecipeNotConfigured => "browser_service.recipe_not_configured",
        BrowserServiceDisposition::SitePolicyDenied => "browser_service.site_policy_denied",
        BrowserServiceDisposition::NetworkPolicyDenied => "browser_service.network_policy_denied",
        BrowserServiceDisposition::FinancialPolicyDenied => {
            "browser_service.financial_policy_denied"
        }
        BrowserServiceDisposition::StaleGeneration => "browser_service.stale_generation",
        BrowserServiceDisposition::LeaseExpired => "browser_service.lease_expired",
        BrowserServiceDisposition::Cancelled => "browser_service.cancelled",
        BrowserServiceDisposition::TimedOut => "browser_service.timed_out",
        BrowserServiceDisposition::BackendUnavailable => "browser_service.backend_unavailable",
        BrowserServiceDisposition::OutcomeUnknown => "browser_service.outcome_unknown",
        BrowserServiceDisposition::Failed => "browser_service.failed",
    }
}

fn browser_tool_failure(
    code: &str,
    context: &YichenToolExecutionContext,
    handler_ref: &str,
    arguments: &Value,
) -> YichenToolHandlerOutcome {
    YichenToolHandlerOutcome::Failed {
        status: YichenToolCallStatus::Failed,
        error: browser_error(code, context, handler_ref, arguments),
    }
}

fn browser_error(
    code: &str,
    context: &YichenToolExecutionContext,
    handler_ref: &str,
    arguments: &Value,
) -> ErrorEnvelope {
    let (category, retryability) = error_classification(code);
    let mut error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Error,
        context.trace_id.clone(),
    )
    .expect("static BrowserService error envelope is valid");
    add_browser_recovery(&mut error, context, handler_ref, arguments);
    error
}

fn add_browser_recovery(
    error: &mut ErrorEnvelope,
    context: &YichenToolExecutionContext,
    handler_ref: &str,
    arguments: &Value,
) {
    let (layer, reason, action) = match error.code.as_str() {
        "browser_service.financial_policy_denied" => (
            "financial_hard_policy",
            "Financial destinations and unclassified nonlocal IP URLs are forbidden for AI and manual browsing. Site permissions and confirmations cannot override this restriction.",
            "browser.service.choose_nonfinancial_destination",
        ),
        "browser_service.user_authorization_required" | "browser_service.site_policy_denied" => (
            "site_policy",
            "An explicit site policy blocks this operation. No browser approval popup is pending; review Browser menu > Agent site permissions.",
            "browser.service.site_policy_settings",
        ),
        "browser_service.tool_user_authorization_required" => (
            "personal_browser_availability",
            "The personal browser is not available in the current desktop mode; this is not a pending site authorization popup.",
            "browser.service.personal_browser_settings",
        ),
        "browser_service.authentication_required"
        | "browser_service.tool_authentication_required" => (
            "formal_identity",
            "Browser tools require the active authenticated formal device identity.",
            "identity.formal_authentication",
        ),
        "browser_service.recipe_not_configured" => (
            "managed_recipe_configuration",
            "No trusted recipe is configured for this reference. Do not invent a recipe or request site authorization; use observe/find for page reading.",
            "browser.service.browser_observe",
        ),
        "browser_service.outcome_unknown" | "browser_service.previous_attempt_outcome_unknown" => (
            "operation_closure",
            "The operation outcome is unknown. Reconcile its recorded operation before retrying an action.",
            "browser.service.browser_reconcile",
        ),
        "browser_service.lease_expired" => (
            "lease",
            "The lease is no longer usable. Acquire a new lease before reopening the required page.",
            "browser.service.browser_acquire",
        ),
        "browser_service.stale_generation" => (
            "page_generation",
            "The page or element generation is stale. Read status and resolve fresh page/element references before retrying.",
            "browser.service.browser_status",
        ),
        "browser_service.network_policy_denied" => (
            "network_policy",
            "The destination is blocked by the network safety policy. Site permission changes cannot bypass this restriction.",
            "browser.service.review_network_destination",
        ),
        _ => return,
    };
    for (key, value) in [
        ("authorization_layer", SafeValue::String(layer.to_owned())),
        ("reason", SafeValue::String(reason.to_owned())),
        ("handler_ref", SafeValue::String(handler_ref.to_owned())),
        (
            "operation_ref",
            SafeValue::String(browser_service_call_key(&context.call_id)),
        ),
    ] {
        if error.safe_params.len() < 16 || error.safe_params.contains_key(key) {
            error.safe_params.insert(key.to_owned(), value);
        }
    }
    // Only the requested origin is known here; redirects may be blocked elsewhere.
    if let Some(origin) = arguments
        .get("destination")
        .and_then(Value::as_str)
        .and_then(|value| super::settings::canonical_http_origin(value).ok())
        .filter(|origin| origin.len() <= 256)
        && error.safe_params.len() < 16
    {
        error
            .safe_params
            .insert("requested_origin".to_owned(), SafeValue::String(origin));
    }
    if error.suggested_actions.len() < 8
        && !error.suggested_actions.iter().any(|item| item == action)
    {
        error.suggested_actions.push(action.to_owned());
    }
}

impl BrowserYichenToolHandler {
    fn execute_inner(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let app = self
            .app
            .lock()
            .map_err(|_| "browser_service.host_unavailable")?
            .clone()
            .ok_or("browser_service.host_unavailable")?;
        let browser_call_key = browser_service_call_key(&context.call_id);
        let caller = browser_service_caller(context, &browser_call_key)?;
        let invocation =
            browser_service_invocation(&self.handler_ref, context, arguments, &browser_call_key)?;
        let host = app.state::<BrowserServiceHost>();
        let output = tauri::async_runtime::block_on(host.invoke_standard_tool(
            &app,
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            caller,
            invocation,
        ))?;
        // Failure results cannot carry output attachments in the tool contract.
        // Keep partial artifacts in the host rather than ACKing an undelivered payload.
        if !successful_business_response(&output.response) {
            return Ok(output.response);
        }
        if let Some(failure) = output.artifact_egress_failures.first() {
            return Err(failure.code);
        }
        if output.artifacts.len() > 16 {
            return Err("browser_service.artifact_egress_too_large");
        }
        let mut response = output.response;
        let receipts = output
            .artifacts
            .iter()
            .map(|artifact| artifact.receipt.clone())
            .collect::<Vec<_>>();
        if !output.artifacts.is_empty() {
            let attachment_store = app.state::<ConversationAttachmentStore>();
            let mut staged_attachment_ids = Vec::new();
            let projection = project_artifacts(
                &attachment_store,
                &context.actor_id,
                output.artifacts,
                &mut staged_attachment_ids,
            );
            let (attachments, artifact_contents, staged_at_unix_ms) = match projection {
                Ok(value) => value,
                Err(code) => {
                    discard_staged_attachments(
                        &attachment_store,
                        &context.actor_id,
                        &staged_attachment_ids,
                    );
                    return Err(code);
                }
            };
            let Some(response_object) = response.as_object_mut() else {
                discard_staged_attachments(
                    &attachment_store,
                    &context.actor_id,
                    &staged_attachment_ids,
                );
                return Err("browser_service.tool_response_invalid");
            };
            if !attachments.is_empty() {
                response_object.insert(
                    "_response_attachments".to_owned(),
                    Value::Array(attachments),
                );
            }
            if !artifact_contents.is_empty() {
                response_object.insert(
                    "artifact_contents".to_owned(),
                    Value::Array(artifact_contents),
                );
            }
            let response_is_bounded = serde_json::to_vec(&response)
                .map(|bytes| bytes.len() <= self.max_result_bytes as usize)
                .unwrap_or(false);
            if !response_is_bounded {
                discard_staged_attachments_at(
                    &attachment_store,
                    &context.actor_id,
                    &staged_attachment_ids,
                    staged_at_unix_ms,
                );
                return Err("browser_service.artifact_egress_too_large");
            }
            if let Err(code) = host.acknowledge_standard_tool_artifacts(
                &app.state::<DesktopIdentityState>(),
                &app.state::<DesktopModeState>(),
                output.operation,
                &receipts,
            ) {
                discard_staged_attachments_at(
                    &attachment_store,
                    &context.actor_id,
                    &staged_attachment_ids,
                    staged_at_unix_ms,
                );
                return Err(code);
            }
        }
        Ok(response)
    }
}

fn successful_business_response(response: &Value) -> bool {
    response["outcome"]["status"].as_str() == Some("succeeded")
        && response["outcome"]["data"]["context"]["disposition"].as_str() == Some("succeeded")
}

fn browser_service_invocation(
    handler_ref: &str,
    context: &YichenToolExecutionContext,
    arguments: &Value,
    browser_call_key: &str,
) -> Result<BrowserServiceToolInvocation, &'static str> {
    Ok(BrowserServiceToolInvocation {
        handler_ref: handler_ref.to_owned(),
        arguments: arguments.clone(),
        trace: TraceContext::root(context.trace_id.clone(), "0000000000000001".to_owned())
            .map_err(|_| "browser_service.tool_trace_invalid")?,
        command_id: context.call_id.clone(),
        idempotency_key: Some(browser_call_key.to_owned()),
    })
}

fn browser_service_call_key(call_id: &str) -> String {
    format!("{:x}", Sha256::digest(call_id.as_bytes()))[..32].to_owned()
}

fn browser_service_caller(
    context: &YichenToolExecutionContext,
    browser_call_key: &str,
) -> Result<BrowserServiceAuthenticatedCaller, &'static str> {
    BrowserServiceAuthenticatedCaller::from_local_adapter(BrowserServiceCallerAuthorityRef {
        authority_namespace: if context.caller_principal.module_id() == "module.beichen" {
            super::admission::BEICHEN_BROWSER_NAMESPACE.to_owned()
        } else {
            BROWSER_PROVIDER_MODULE.to_owned()
        },
        subject_ref: context.workspace_id.clone(),
        correlation_ref: BrowserServiceOperationCorrelationRef::new(browser_call_key.to_owned())
            .map_err(|_| "browser_service.authenticated_caller_invalid")?,
        generation: BrowserServiceGeneration::new(1)
            .map_err(|_| "browser_service.authenticated_caller_invalid")?,
    })
}

fn project_artifacts(
    store: &ConversationAttachmentStore,
    person_id: &str,
    artifacts: Vec<BrowserServiceMaterializedArtifact>,
    staged_attachment_ids: &mut Vec<String>,
) -> Result<(Vec<Value>, Vec<Value>, u64), &'static str> {
    let now_unix_ms = current_unix_ms()?;
    let mut attachments = Vec::new();
    let mut artifact_contents = Vec::new();
    for artifact in artifacts {
        if artifact.receipt.kind == BrowserServiceArtifactKind::Capture {
            if artifact.media_type != "image/png" {
                return Err("browser_service.artifact_egress_unsupported");
            }
            let staged = store
                .stage_image_png(person_id, &artifact.bytes, now_unix_ms)
                .map_err(|_| "browser_service.artifact_egress_unavailable")?;
            staged_attachment_ids.push(staged.attachment_id.clone());
            let materialized = store
                .materialize_for_sidecar(person_id, std::slice::from_ref(&staged), now_unix_ms)
                .map_err(|_| "browser_service.artifact_egress_unavailable")?
                .into_iter()
                .next()
                .ok_or("browser_service.artifact_egress_unavailable")?;
            attachments.push(json!({
                "attachment_id": staged.attachment_id,
                "media_type": "image",
                "filename": format!("browser-{}.png", artifact.receipt.artifact_ref.as_str()),
                "mime_type": "image/png",
                "size_bytes": materialized.size_bytes,
                "locators": [{
                    "kind": "local_path",
                    "value": materialized.local_path,
                    "temporary": true
                }],
                "metadata": {
                    "yichen_browser_service": true,
                    "artifact_ref": artifact.receipt.artifact_ref,
                    "content_digest": artifact.receipt.content_digest,
                    "provenance": artifact.receipt.provenance
                }
            }));
            continue;
        }

        if !matches!(
            artifact.media_type.as_str(),
            "application/json" | "text/html" | "text/plain"
        ) {
            return Err("browser_service.artifact_egress_unsupported");
        }
        let content = String::from_utf8(artifact.bytes)
            .map_err(|_| "browser_service.artifact_egress_unsupported")?;
        artifact_contents.push(json!({
            "artifact_ref": artifact.receipt.artifact_ref,
            "kind": artifact.receipt.kind,
            "media_type": artifact.media_type,
            "content": content
        }));
    }
    Ok((attachments, artifact_contents, now_unix_ms))
}

fn discard_staged_attachments(
    store: &ConversationAttachmentStore,
    person_id: &str,
    attachment_ids: &[String],
) {
    if let Ok(now_unix_ms) = current_unix_ms() {
        discard_staged_attachments_at(store, person_id, attachment_ids, now_unix_ms);
    }
}

fn discard_staged_attachments_at(
    store: &ConversationAttachmentStore,
    person_id: &str,
    attachment_ids: &[String],
    now_unix_ms: u64,
) {
    for attachment_id in attachment_ids {
        let _ = store.discard(person_id, attachment_id, now_unix_ms);
    }
}

fn current_unix_ms() -> Result<u64, &'static str> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "browser_service.artifact_egress_unavailable")?
        .as_millis();
    u64::try_from(millis).map_err(|_| "browser_service.artifact_egress_unavailable")
}

fn error_classification(code: &str) -> (ErrorCategory, Retryability) {
    match code {
        "browser_service.financial_policy_denied" => {
            return (ErrorCategory::Authorization, Retryability::Never);
        }
        "browser_service.recipe_not_configured" => {
            return (ErrorCategory::DependencyUnavailable, Retryability::Manual);
        }
        "browser_service.outcome_unknown"
        | "browser_service.previous_attempt_outcome_unknown"
        | "browser_service.stale_generation"
        | "browser_service.lease_expired" => {
            return (ErrorCategory::Conflict, Retryability::Manual);
        }
        "browser_service.site_policy_denied"
        | "browser_service.network_policy_denied"
        | "browser_service.automation_prohibited"
        | "browser_service.access_challenge" => {
            return (ErrorCategory::Authorization, Retryability::Manual);
        }
        "browser_service.timed_out" | "browser_service.cancelled" => {
            return (ErrorCategory::TemporarilyUnavailable, Retryability::Manual);
        }
        _ => {}
    }
    if code.contains("authentication") {
        return (ErrorCategory::Authentication, Retryability::Never);
    }
    if code.contains("authorization") {
        return (ErrorCategory::Authorization, Retryability::Manual);
    }
    if code.contains("unsupported") || code.contains("too_large") {
        return (ErrorCategory::Validation, Retryability::Never);
    }
    if code.contains("invalid") || code.contains("mismatch") || code.contains("unknown") {
        return (ErrorCategory::Validation, Retryability::Never);
    }
    if code.contains("unavailable")
        || code.contains("backend")
        || code.contains("surface")
        || code.contains("egress")
    {
        return (
            ErrorCategory::DependencyUnavailable,
            Retryability::Automatic,
        );
    }
    (ErrorCategory::Internal, Retryability::Manual)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use super::*;
    use crate::browser_service::STANDARD_TOOL_HANDLER_REFS;
    use yichen_contracts::{
        BrowserServiceArtifactProvenance, BrowserServiceArtifactReceipt, BrowserServiceArtifactRef,
        BrowserServiceContentDigest, BrowserServiceHttpUrl, BrowserServicePageId,
        BrowserServicePageRef, BrowserServiceReceiptRef, YichenToolCallOrigin,
    };

    fn execution_context() -> YichenToolExecutionContext {
        YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: yichen_tool_registry::YichenToolCallerPrincipal::module(
                BROWSER_PROVIDER_MODULE,
                "browser-test",
            )
            .expect("caller principal"),
            call_id: format!("call_{}", "1".repeat(32)),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        }
    }

    fn domain_response(disposition: BrowserServiceDisposition) -> Value {
        json!({
            "outcome": {
                "status": "succeeded",
                "data": {
                    "context": BrowserServiceResultContext {
                        schema_version: yichen_contracts::BROWSER_SERVICE_SCHEMA_VERSION,
                        disposition,
                        outcome_known: disposition != BrowserServiceDisposition::OutcomeUnknown,
                        receipt_ref: Some(
                            BrowserServiceReceiptRef::new("browser-test-receipt").expect("receipt"),
                        ),
                        artifact_refs: Vec::new(),
                    }
                }
            }
        })
    }

    #[test]
    fn yichen_package_is_projected_from_the_workbench_manifest() {
        let package = yichen_tool_package().expect("browser package");
        let tool_names = package
            .tools
            .iter()
            .map(|tool| {
                tool.tool_id
                    .strip_prefix("browser.service.")
                    .expect("browser tool namespace")
                    .to_owned()
            })
            .collect::<BTreeSet<_>>();
        let manifest: BrowserPackageManifest = serde_json::from_str(include_str!(
            "../../../../../tool_packages/browser.service/manifest.json"
        ))
        .expect("manifest");
        assert_eq!(
            tool_names,
            manifest
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect()
        );
        assert_eq!(
            manifest
                .tools
                .iter()
                .map(|tool| tool.handler_ref.as_str())
                .collect::<BTreeSet<_>>(),
            STANDARD_TOOL_HANDLER_REFS.iter().copied().collect()
        );
    }

    #[test]
    fn all_registered_browser_tools_use_the_executor_confirmation_contract() {
        let package = yichen_tool_package().expect("browser package");
        assert_eq!(package.tools.len(), 16);
        for tool in package.tools {
            assert_eq!(tool.provider_module, BROWSER_PROVIDER_MODULE);
            assert_eq!(tool.workspace_scopes, [YichenToolWorkspaceScope::Personal]);
            assert_eq!(tool.identity_kinds, [YichenToolIdentityKind::FormalDevice]);
            let is_page_action = matches!(
                tool.tool_id.as_str(),
                "browser.service.browser_act" | "browser.service.browser_extract"
            );
            assert_eq!(
                yichen_tool_executor::requires_tool_confirmation(
                    &tool,
                    YichenToolCallOrigin::BeichenGateway,
                ),
                is_page_action,
                "confirmation policy for {}",
                tool.tool_id
            );
            if is_page_action {
                assert_eq!(tool.side_effect, YichenToolSideEffect::External);
                assert_eq!(tool.risk, ConfirmationRisk::Consequential);
            }
            let mut explicitly_confirmed = tool;
            explicitly_confirmed.confirmation_policy =
                YichenToolConfirmationPolicy::BeforeExecution;
            assert!(yichen_tool_executor::requires_tool_confirmation(
                &explicitly_confirmed,
                YichenToolCallOrigin::BeichenGateway,
            ));
        }
    }

    #[test]
    fn domain_rejections_never_become_success_and_keep_receipt_evidence() {
        let context = execution_context();
        for disposition in [
            BrowserServiceDisposition::AuthenticationRequired,
            BrowserServiceDisposition::UserAuthorizationRequired,
            BrowserServiceDisposition::AccessChallenge,
            BrowserServiceDisposition::AutomationProhibited,
            BrowserServiceDisposition::RecipeNotConfigured,
            BrowserServiceDisposition::SitePolicyDenied,
            BrowserServiceDisposition::NetworkPolicyDenied,
            BrowserServiceDisposition::FinancialPolicyDenied,
            BrowserServiceDisposition::StaleGeneration,
            BrowserServiceDisposition::LeaseExpired,
            BrowserServiceDisposition::Cancelled,
            BrowserServiceDisposition::TimedOut,
            BrowserServiceDisposition::BackendUnavailable,
            BrowserServiceDisposition::OutcomeUnknown,
            BrowserServiceDisposition::Failed,
        ] {
            let outcome = browser_tool_outcome(
                domain_response(disposition),
                &context,
                "browser_service.open",
                &json!({"destination": "https://example.com/private?token=secret#auth"}),
            );
            let YichenToolHandlerOutcome::Failed { status, error } = outcome else {
                panic!("{disposition:?} must not become a successful tool result");
            };
            assert_eq!(error.code, disposition_error_code(disposition));
            error.validate().expect("valid failure envelope");
            assert_eq!(
                error.safe_params.get("receipt_ref"),
                Some(&SafeValue::String("browser-test-receipt".to_owned()))
            );
            assert_eq!(
                error.safe_params.get("outcome_known"),
                Some(&SafeValue::Boolean(
                    disposition != BrowserServiceDisposition::OutcomeUnknown
                ))
            );
            assert!(matches!(
                status,
                YichenToolCallStatus::Failed
                    | YichenToolCallStatus::Cancelled
                    | YichenToolCallStatus::TimedOut
                    | YichenToolCallStatus::Uncertain
            ));
            if disposition == BrowserServiceDisposition::OutcomeUnknown {
                assert_eq!(status, YichenToolCallStatus::Uncertain);
                assert_eq!(error.retryability, Retryability::Manual);
            }
            if disposition == BrowserServiceDisposition::FinancialPolicyDenied {
                assert_eq!(error.retryability, Retryability::Never);
                assert_eq!(
                    error.safe_params.get("authorization_layer"),
                    Some(&SafeValue::String("financial_hard_policy".to_owned()))
                );
            }
            if matches!(
                disposition,
                BrowserServiceDisposition::UserAuthorizationRequired
                    | BrowserServiceDisposition::SitePolicyDenied
            ) {
                assert_eq!(
                    error.safe_params.get("authorization_layer"),
                    Some(&SafeValue::String("site_policy".to_owned()))
                );
                assert_eq!(
                    error.safe_params.get("requested_origin"),
                    Some(&SafeValue::String("https://example.com".to_owned()))
                );
                assert!(
                    error
                        .suggested_actions
                        .contains(&"browser.service.site_policy_settings".to_owned())
                );
                assert!(
                    !serde_json::to_string(&error)
                        .expect("error JSON")
                        .contains("secret")
                );
            }
        }
        let response = domain_response(BrowserServiceDisposition::Succeeded);
        assert_eq!(
            browser_tool_outcome(
                response.clone(),
                &context,
                "browser_service.open",
                &json!({})
            ),
            YichenToolHandlerOutcome::Succeeded(response)
        );
    }

    #[test]
    fn outer_failure_and_mode_authorization_remain_distinct_from_site_policy() {
        let context = execution_context();
        let error = browser_error(
            "browser_service.tool_user_authorization_required",
            &context,
            "browser_service.acquire",
            &json!({}),
        );
        let outcome = browser_tool_outcome(
            json!({"outcome": {"status": "failed", "error": error}}),
            &context,
            "browser_service.acquire",
            &json!({}),
        );
        let YichenToolHandlerOutcome::Failed { error, .. } = outcome else {
            panic!("mode refusal must remain failed");
        };
        assert_eq!(
            error.code,
            "browser_service.tool_user_authorization_required"
        );
        assert_eq!(
            error.safe_params.get("authorization_layer"),
            Some(&SafeValue::String(
                "personal_browser_availability".to_owned()
            ))
        );
        error.validate().expect("valid mode failure");
    }

    #[test]
    fn malformed_business_context_fails_closed() {
        let context = execution_context();
        let mut response = domain_response(BrowserServiceDisposition::Succeeded);
        response["outcome"]["data"]["context"]["outcome_known"] = json!(false);
        for response in [response, json!({"outcome": {"status": "succeeded"}})] {
            let outcome =
                browser_tool_outcome(response, &context, "browser_service.open", &json!({}));
            let YichenToolHandlerOutcome::Failed { error, .. } = outcome else {
                panic!("invalid business result must fail closed");
            };
            assert_eq!(error.code, "browser_service.tool_response_invalid");
        }
    }

    #[test]
    fn unsuccessful_partial_extraction_is_not_acknowledged_as_success() {
        let context = execution_context();
        let mut response = domain_response(BrowserServiceDisposition::Cancelled);
        response["outcome"]["data"]["context"]["artifact_refs"] = json!(["partial-artifact"]);
        assert!(!successful_business_response(&response));
        let YichenToolHandlerOutcome::Failed { error, status } =
            browser_tool_outcome(response, &context, "browser_service.extract", &json!({}))
        else {
            panic!("partial cancelled extraction must not become success");
        };
        assert_eq!(status, YichenToolCallStatus::Cancelled);
        assert_eq!(
            error.safe_params.get("artifact_ref"),
            Some(&SafeValue::String("partial-artifact".to_owned()))
        );
        assert_eq!(
            error.safe_params.get("artifact_count"),
            Some(&SafeValue::Integer(1))
        );
        assert!(successful_business_response(&domain_response(
            BrowserServiceDisposition::Succeeded
        )));
    }

    #[test]
    fn browser_invocation_preserves_raw_command_id_and_scopes_the_stable_browser_key() {
        let raw_call_id = format!("call_{}", "1".repeat(32));
        let mut context = YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: yichen_tool_registry::YichenToolCallerPrincipal::module(
                BROWSER_PROVIDER_MODULE,
                "browser-test",
            )
            .expect("caller principal"),
            call_id: raw_call_id.clone(),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };
        let browser_key = browser_service_call_key(&raw_call_id);
        let invocation = browser_service_invocation(
            "browser_service.open",
            &context,
            &json!({"destination": "https://example.com"}),
            &browser_key,
        )
        .expect("browser invocation");
        let caller = browser_service_caller(&context, &browser_key).expect("browser caller");

        assert_eq!(invocation.command_id, raw_call_id);
        assert_eq!(
            invocation.idempotency_key.as_deref(),
            Some(browser_key.as_str())
        );
        assert_eq!(caller.claim().correlation_ref.as_str(), browser_key);
        assert_eq!(browser_service_call_key(&context.call_id), browser_key);
        assert_ne!(
            browser_service_call_key(&format!("call_{}", "2".repeat(32))),
            browser_key
        );
        for (module, namespace) in [
            ("module.beichen", super::super::admission::BEICHEN_BROWSER_NAMESPACE),
            ("module.beichen.remote", BROWSER_PROVIDER_MODULE),
            ("module.llm_workbench", BROWSER_PROVIDER_MODULE),
        ] {
            context.caller_principal = yichen_tool_registry::YichenToolCallerPrincipal::module(module, "browser-test").unwrap();
            let caller = browser_service_caller(&context, &browser_key).unwrap();
            assert_eq!(caller.claim().authority_namespace, namespace);
        }
    }

    #[test]
    fn capture_projection_uses_the_managed_sidecar_root_and_supports_failure_cleanup() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-tool-attachment-test-{}-{}",
            std::process::id(),
            current_unix_ms().expect("test clock")
        ));
        std::fs::create_dir_all(&root).expect("test root");
        let store = ConversationAttachmentStore::new(
            &root,
            Arc::new(yichen_files::ControlledFileRegistry::default()),
        )
        .expect("attachment store");
        let operation = BrowserServiceOperationCorrelationRef::new("browser-operation-test")
            .expect("operation");
        let bytes = b"\x89PNG\r\n\x1a\n0000000000000000".to_vec();
        let receipt = BrowserServiceArtifactReceipt {
            artifact_ref: BrowserServiceArtifactRef::new("capture-artifact-test")
                .expect("artifact ref"),
            kind: BrowserServiceArtifactKind::Capture,
            content_digest: BrowserServiceContentDigest::new("a".repeat(64)).expect("digest"),
            byte_length: bytes.len() as u64,
            provenance: BrowserServiceArtifactProvenance {
                operation,
                page: BrowserServicePageRef {
                    page_ref: BrowserServicePageId::new("page-test").expect("page"),
                    generation: BrowserServiceGeneration::new(1).expect("page generation"),
                },
                document_generation: BrowserServiceGeneration::new(1).expect("document generation"),
                final_url: BrowserServiceHttpUrl::new("https://example.com/").expect("URL"),
                document_digest: BrowserServiceContentDigest::new("b".repeat(64))
                    .expect("document digest"),
                produced_at_unix_ms: 1,
            },
        };
        let mut staged = Vec::new();

        let (attachments, contents, _) = project_artifacts(
            &store,
            &"1".repeat(64),
            vec![BrowserServiceMaterializedArtifact {
                receipt,
                media_type: "image/png".to_owned(),
                bytes,
            }],
            &mut staged,
        )
        .expect("capture projection");

        assert!(contents.is_empty());
        assert_eq!(attachments.len(), 1);
        let path = std::path::PathBuf::from(
            attachments[0]["locators"][0]["value"]
                .as_str()
                .expect("local path"),
        );
        let upload_root = root
            .join("1".repeat(64))
            .join("uploads")
            .canonicalize()
            .expect("managed uploads root");
        assert!(
            path.starts_with(&upload_root),
            "capture path {path:?} must stay within {upload_root:?}"
        );
        assert!(path.is_file());
        discard_staged_attachments(&store, &"1".repeat(64), &staged);
        assert!(!path.exists());
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }
}
