use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserServiceArtifactKind, BrowserServiceCallerAuthorityRef, BrowserServiceDisposition,
    BrowserServiceGeneration, BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef, BrowserServicePageRef, BrowserServiceResultContext,
    ConfirmationRisk, ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability, SafeValue,
    TraceContext, YichenToolCallStatus, YichenToolConfirmationPolicy, YichenToolDefinition,
    YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage,
    YichenToolSideEffect, YichenToolWorkspaceScope,
};
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};
use yichen_tool_registry::YichenToolCallerPrincipal;
use yichen_tool_registry::YichenToolVisibilityContext;
use yichen_transfer::ConversationAttachmentStore;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::mode::DesktopModeState;

use super::admission::BrowserInvocationFence;
use super::{
    BrowserServiceAuthenticatedCaller, BrowserServiceHost, BrowserServiceMaterializedArtifact, ConversationBrowserScope,
    BrowserServiceToolInvocation,
};

pub(crate) const BROWSER_PROVIDER_MODULE: &str = "module.browser";
const NATIVE_BEICHEN_PRINCIPAL: &str = "module.beichen.local";
const ACQUIRE: &str = "browser_service.acquire";
const PRESENT: &str = "browser_service.native_present";
pub(crate) const BEICHEN_BROWSER_ACQUIRE_TOOL: &str = "browser.service.browser_acquire";
pub(crate) const BEICHEN_BROWSER_PRESENT_TOOL: &str = "browser.service.browser_present";
pub(crate) const BEICHEN_BROWSER_TOOL_PREFIX: &str = "browser.service.";
// The handoff expires independently of the staged attachment's storage TTL.
const BROWSER_CAPTURE_HANDOFF_TTL_MS: u64 = 5 * 60 * 1_000;

pub(crate) struct NativeBeichenBrowserRun {
    app: AppHandle,
    identity: AuthenticatedInterconnectScope,
    conversation: ConversationBrowserScope,
    parent_request_id: String,
    desktop_worker_generation: u64,
    worker: yichen_managed_sidecar::ManagedSidecarRuntimeWitness,
    cancelled: Arc<AtomicBool>,
    lifetime: Arc<NativeBeichenBrowserLifetime>,
}

#[derive(Default)]
struct NativeBeichenBrowserLifetime { retired: AtomicBool }

impl NativeBeichenBrowserLifetime {
    fn bind() -> (Arc<Self>, NativeBeichenBrowserRetirement) {
        let lifetime = Arc::new(Self::default());
        let retirement = NativeBeichenBrowserRetirement(Arc::clone(&lifetime));
        (lifetime, retirement)
    }

    fn check(&self) -> Result<(), &'static str> {
        if self.retired.load(Ordering::Acquire) {
            return Err("browser_service.beichen_conversation_scope_retired");
        }
        Ok(())
    }
}

pub(crate) struct NativeBeichenBrowserRetirement(Arc<NativeBeichenBrowserLifetime>);

impl Drop for NativeBeichenBrowserRetirement {
    fn drop(&mut self) {
        self.0.retired.store(true, Ordering::Release);
    }
}

impl NativeBeichenBrowserRun {
    pub(crate) fn new(
        app: AppHandle,
        identity: AuthenticatedInterconnectScope,
        session: &str,
        desktop_worker_generation: u64,
        parent_request_id: String,
        worker: yichen_managed_sidecar::ManagedSidecarRuntimeWitness,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(Arc<Self>, NativeBeichenBrowserRetirement), &'static str> {
        if !worker.is_current() || cancelled.load(Ordering::Acquire) {
            return Err("browser_service.beichen_conversation_scope_retired");
        }
        // The desktop incarnation is unique across manager replacements;
        // a new manager can start its independent witness counter at one.
        let conversation = ConversationBrowserScope::from_native_beichen(&identity, session, desktop_worker_generation)?;
        let (lifetime, retirement) = NativeBeichenBrowserLifetime::bind();
        Ok((Arc::new(Self {
            app, identity, conversation, parent_request_id, desktop_worker_generation, worker, cancelled, lifetime,
        }), retirement))
    }

    fn check_current(&self) -> Result<(), &'static str> {
        self.lifetime.check()?;
        if self.cancelled.load(Ordering::Acquire) || !self.worker.is_current() {
            return Err("browser_service.beichen_conversation_scope_retired");
        }
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.identity)?;
        self.conversation.check_current_beichen(&self.app)
    }

    pub(crate) fn local_document_offer(&self, request: &yichen_contracts::SidecarHostRequest)
        -> Result<Value, &'static str> {
        self.check_current()?;
        if request.parent_request_id != self.parent_request_id {
            return Err("browser.document_scope_denied");
        }
        #[cfg(windows)]
        {
            use crate::browser::local_document::beichen_files;
            let invalid = |_| "browser.document_manifest_invalid";
            let result = match request.operation.as_str() {
                "beichen.browser.document.status" if request.payload == json!({}) =>
                    json!({"available": crate::browser::local_document::can_accept_document(&self.app)?}),
                "beichen.browser.document.offer_receipt" => json!({"receipt": beichen_files::lookup(
                    &self.app, &self.conversation, &self.parent_request_id,
                    serde_json::from_value(request.payload.clone()).map_err(invalid)?)?}),
                "beichen.browser.document.stage" => json!(beichen_files::stage(&self.app, &self.conversation,
                    &self.parent_request_id, serde_json::from_value(request.payload.clone()).map_err(invalid)?,
                    || self.check_current())?),
                "beichen.browser.document.commit" => json!(beichen_files::commit(&self.app, &self.conversation,
                    &self.parent_request_id, serde_json::from_value(request.payload.clone()).map_err(invalid)?,
                    || self.check_current())?),
                _ => return Err("browser.document_scope_denied"),
            };
            self.check_current()?;
            Ok(result)
        }
        #[cfg(not(windows))]
        Err("browser.document_isolation_unavailable")
    }

    pub(crate) fn local_public_read(&self, request: &yichen_contracts::SidecarHostRequest,
        native_main_renderer: bool) -> Result<Value, &'static str> {
        use super::public_read;

        let (url, expected) = public_read::admitted_target(request, &self.parent_request_id, native_main_renderer)?;
        let result = tauri::async_runtime::block_on(public_read::read(url, expected, |url| self.public_read_generation(url)))?;
        serde_json::to_value(result).map_err(|_| "browser_service.public_read_evidence_invalid")
    }

    pub(crate) fn local_public_read_policy(&self, request: &yichen_contracts::SidecarHostRequest,
        native_main_renderer: bool) -> Result<Value, &'static str> {
        let url = super::public_read::admitted_policy_target(request, &self.parent_request_id, native_main_renderer)?;
        Ok(json!({"site_policy_generation": self.public_read_generation(url.as_str())?}))
    }

    pub(crate) fn local_public_media_policy(&self, request: &yichen_contracts::SidecarHostRequest,
        native_main_renderer: bool) -> Result<Value, &'static str> {
        use super::public_read;

        public_read::require_parent(request, &self.parent_request_id, native_main_renderer,
            public_read::MEDIA_POLICY_OPERATION)?;
        self.check_current()?;
        public_read::require_current_main(&self.app)?;
        let result = public_read::public_media_policy(&self.app, &self.identity, request.payload.clone())?;
        self.check_current()?;
        public_read::require_current_main(&self.app)?;
        Ok(result)
    }

    fn public_read_generation(&self, url: &str) -> Result<u64, &'static str> {
        self.check_current()?;
        super::public_read::require_current_main(&self.app)?;
        let generation = super::public_read::site_read_generation(&self.app, &self.identity, url)?;
        self.check_current()?;
        Ok(generation)
    }

    fn check(&self, context: &YichenToolExecutionContext) -> Result<(), &'static str> {
        if context.caller_principal != self.preparation_principal()?
            || context.actor_id != self.identity.native.owner_person_id
            || context.workspace_id != self.identity.native.personal_workspace_id
        {
            return Err("browser_service.beichen_conversation_scope_retired");
        }
        self.check_current()
    }

    fn preparation_principal(&self) -> Result<YichenToolCallerPrincipal, &'static str> {
        let correlation = BrowserServiceOperationCorrelationRef::new("beichen-browser-preparation")
            .map_err(|_| "browser_service.authenticated_caller_invalid")?;
        let owner = self.conversation.claim(correlation)?;
        let scope = json!([owner.subject_ref, self.parent_request_id]);
        let instance_id = format!("browser-run-{:x}", Sha256::digest(scope.to_string().as_bytes()));
        YichenToolCallerPrincipal::module(NATIVE_BEICHEN_PRINCIPAL, instance_id)
            .map_err(|_| "browser_service.authenticated_caller_invalid")
    }
}

thread_local! {
    static NATIVE_BEICHEN_BROWSER: RefCell<Option<Arc<NativeBeichenBrowserRun>>> = const { RefCell::new(None) };
}

pub(crate) fn with_native_beichen_browser<T>(run: Option<&Arc<NativeBeichenBrowserRun>>, callback: impl FnOnce() -> T) -> T {
    struct Reset(Option<Arc<NativeBeichenBrowserRun>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            NATIVE_BEICHEN_BROWSER.with(|slot| slot.replace(self.0.take()));
        }
    }
    // The existing tool executor calls the registered handler synchronously.
    let _reset = Reset(NATIVE_BEICHEN_BROWSER.with(|slot| slot.replace(run.cloned())));
    callback()
}

pub(crate) fn native_beichen_browser_principal(
    visibility: &YichenToolVisibilityContext,
) -> Result<Option<YichenToolCallerPrincipal>, &'static str> {
    NATIVE_BEICHEN_BROWSER.with(|slot| {
        let slot = slot.borrow();
        let Some(run) = slot.as_ref() else { return Ok(None); };
        run.check_current()?;
        if visibility.caller_principal.module_id() != NATIVE_BEICHEN_PRINCIPAL
            || visibility.actor_id != run.identity.native.owner_person_id
            || visibility.workspace_id != run.identity.native.personal_workspace_id
        {
            return Err("browser_service.beichen_conversation_scope_required");
        }
        run.preparation_principal().map(Some)
    })
}

pub(crate) fn dispatch_native_document_tool(tool_id: &str, ctx: &YichenToolExecutionContext, arguments: &Value)
    -> Result<Value, &'static str> {
    let run = NATIVE_BEICHEN_BROWSER.with(|slot| slot.borrow().clone())
        .ok_or("browser.document_scope_denied")?;
    run.check(ctx)?;
    let current = Arc::clone(&run);
    crate::browser::local_document::model::beichen_execute(&run.app, run.conversation.clone(),
        &run.parent_request_id, run.desktop_worker_generation, tool_id, ctx, arguments,
        move || current.check_current().is_ok())
}

pub(crate) fn native_beichen_document_available(visibility: &YichenToolVisibilityContext) -> bool {
    if !native_beichen_browser_principal(visibility).is_ok_and(|principal| principal.is_some()) { return false; }
    NATIVE_BEICHEN_BROWSER.with(|slot| slot.borrow().as_ref().is_some_and(|run|
        crate::browser::local_document::can_accept_document(&run.app) == Ok(true)))
}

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
    let reference_schemas = manifest.tools.iter().find(|tool| tool.handler_ref == "browser_service.observe")
        .and_then(|tool| tool.argument_schema.get("$defs")).cloned().ok_or("browser_service.manifest_invalid")?;
    let mut tools = manifest
        .tools
        .into_iter()
        .map(|tool| manifest_tool_definition(&manifest.package_id, tool))
        .collect::<Result<Vec<_>, _>>()?;
    tools.push(manifest_tool_definition(&manifest.package_id, BrowserManifestTool {
        name: "browser_present".to_owned(), version: "1.0".to_owned(), handler_ref: PRESENT.to_owned(),
        description: "Offer an already-ready page from this conversation sidebar to the user. Use the lease, page and document generation from the ready result, then release the temporary lease normally. This does not open the page for the user.".to_owned(),
        argument_schema: json!({"type":"object", "properties":{
            "lease":{"$ref":"#/$defs/lease"}, "page":{"$ref":"#/$defs/page"},
            "document_generation":{"type":"integer","minimum":1,"maximum":9_007_199_254_740_991_u64}},
            "required":["lease","page","document_generation"], "additionalProperties":false, "$defs":reference_schemas}),
        timeout_ms: 10000, max_result_bytes: 1024, max_calls_per_step: 1,
    })?);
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
    let mut input_schema = object_schema(tool.argument_schema)?;
    let mut summary = tool.description;
    if tool.handler_ref == ACQUIRE {
        // This is a native gateway selection, not a BrowserService argument
        // or a Workbench tool/package manifest change.
        input_schema["properties"]["surface"] = json!({
            "enum": ["desktop", "conversation_sidebar"],
            "description": "Only in a local Beichen conversation. Choose the current conversation sidebar or the desktop browser pool. Subsequent calls use the returned lease. Omitting this uses the existing desktop route.",
        });
        summary.push_str(" In a local Beichen conversation, choose the desktop or current conversation sidebar with surface.");
    }
    Ok(YichenToolDefinition {
        tool_id: format!("{package_id}.{}", tool.name),
        package_id: package_id.to_owned(),
        version: normalize_tool_version(&tool.version)?,
        display_name: tool.name.replace('_', " "),
        summary,
        input_schema,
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
    if handler_ref == PRESENT { return (YichenToolSideEffect::Write, ConfirmationRisk::Consequential); }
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
    let mut handlers = manifest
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
        .collect::<Vec<_>>();
    handlers.push((BEICHEN_BROWSER_PRESENT_TOOL.to_owned(), Box::new(PresentPublicPage)));
    Ok(handlers)
}

struct PresentPublicPage;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresentPublicPageRequest {
    lease: BrowserServiceLeaseRef,
    page: BrowserServicePageRef,
    document_generation: BrowserServiceGeneration,
}

impl YichenToolHandler for PresentPublicPage {
    fn execute(&self, context: &YichenToolExecutionContext, arguments: &Value) -> YichenToolHandlerOutcome {
        let result = (|| {
            let run = NATIVE_BEICHEN_BROWSER.with(|slot| slot.borrow().clone())
                .ok_or("browser_service.beichen_conversation_scope_required")?;
            run.check(context)?;
            let request: PresentPublicPageRequest = serde_json::from_value(arguments.clone())
                .map_err(|_| "browser_service.tool_request_invalid")?;
            request.lease.validate().map_err(|_| "browser_service.tool_request_invalid")?;
            request.page.validate().map_err(|_| "browser_service.tool_request_invalid")?;
            request.document_generation.validate().map_err(|_| "browser_service.tool_request_invalid")?;
            let correlation = BrowserServiceOperationCorrelationRef::new(browser_service_call_key(&context.call_id))
                .map_err(|_| "browser_service.authenticated_caller_invalid")?;
            let live = Arc::clone(&run);
            let caller = BrowserServiceAuthenticatedCaller::from_conversation_adapter(run.conversation.clone(), correlation)?
                .with_invocation_fence(BrowserInvocationFence::new(context.deadline_unix_ms,
                    move || live.check_current().is_ok()));
            let host = run.app.state::<BrowserServiceHost>();
            let offer = tauri::async_runtime::block_on(host.offer_conversation_tool_page(&run.app, caller,
                &request.lease, &request.page, request.document_generation.get(), || run.check_current()))?;
            run.check(context).map_err(|_| "browser_service.outcome_unknown")?;
            Ok(json!({"status":"offered", "offer_ref":offer.id, "origin":offer.origin}))
        })();
        match result {
            Ok(value) => YichenToolHandlerOutcome::Succeeded(value),
            Err(code) => browser_tool_failure(code, context, PRESENT, arguments),
        }
    }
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
                status: browser_failure_status(&error.code),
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
        status: browser_failure_status(code),
        error: browser_error(code, context, handler_ref, arguments),
    }
}

fn browser_failure_status(code: &str) -> YichenToolCallStatus {
    if matches!(code, "browser_service.outcome_unknown" | "browser_service.previous_attempt_outcome_unknown") {
        YichenToolCallStatus::Uncertain
    } else {
        YichenToolCallStatus::Failed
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
        "browser_service.chat_quota_reached" => (
            "conversation_tab_quota",
            "The conversation browser pool is full. Close an existing conversation tab before opening another. This request did not switch to the desktop pool.",
            "browser.service.browser_close",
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
        let run = NATIVE_BEICHEN_BROWSER.with(|slot| slot.borrow().clone());
        let (caller, arguments) = route_browser_call(&app, context, &self.handler_ref, arguments, &browser_call_key, run.as_deref())?;
        let caller = if let Some(run) = run.as_ref() {
            let run = Arc::clone(run);
            caller.with_invocation_fence(BrowserInvocationFence::new(
                context.deadline_unix_ms, move || run.check_current().is_ok(),
            ))
        } else {
            caller
        };
        let invocation =
            browser_service_invocation(&self.handler_ref, context, &arguments, &browser_call_key)?;
        let host = app.state::<BrowserServiceHost>();
        let scope = caller.conversation_scope().cloned();
        let _activity = scope.as_ref().map(|scope| host.begin_conversation_browser(scope)).transpose()?;
        if scope.is_some() && self.handler_ref == "browser_service.open" {
            let browser = app.state::<crate::browser::DesktopBrowserState>();
            let identity = app.state::<DesktopIdentityState>();
            let context = crate::browser::authenticated_browser_context(&identity)?
                .ok_or("browser_service.authentication_required")?;
            if browser.conversation_tab_pool_full(&context)? {
                // Native reservation checks the same pool atomically again.
                return Err("browser_service.chat_quota_reached");
            }
        }
        let native_group = match caller.claim().authority_namespace.as_str() {
            super::admission::BEICHEN_BROWSER_NAMESPACE => Some("beichen_desktop"),
            _ if run.is_some() && scope.is_some() => Some("beichen_sidebar"),
            _ => None,
        };
        let publish = |phase, outcome, elapsed_ms, artifact_refs: Vec<String>| {
            if let Some(lane) = native_group {
                crate::llm_workbench::publish_workbench_group_observation(&app, &context.actor_id, json!({
                    "phase": phase, "package_id": "browser.service", "browser_lane": lane,
                    "version_sha256": crate::llm_workbench::BROWSER_SERVICE_PACKAGE_DIGEST,
                    "execution_id": "beichen-browser", "attempt_ref": browser_call_key,
                    "execution_harness": "beichen", "outcome": outcome,
                    "elapsed_ms": elapsed_ms, "artifact_refs": artifact_refs,
                }));
            }
        };
        publish("start", None::<&str>, None::<u64>, Vec::new());
        let started = Instant::now();
        let result = tauri::async_runtime::block_on(host.invoke_standard_tool(
            &app,
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopModeState>(),
            caller,
            invocation,
        ));
        let elapsed = u64::try_from(started.elapsed().as_millis()).ok();
        let output = match result {
            Ok(output) => {
                let status = crate::llm_workbench::browser_sequence_outcome(&output.response);
                let artifacts = output.artifacts.iter().take(16)
                    .map(|item| item.receipt.artifact_ref.as_str().to_owned()).collect();
                publish("terminal", Some(status), elapsed, artifacts);
                output
            }
            Err(error) => {
                publish("terminal", Some("unknown"), elapsed, Vec::new());
                return Err(error);
            }
        };
        if run.as_ref().is_some_and(|run| run.check(context).is_err()) {
            // The operation might already be dispatched. Do not reclassify
            // the result as a safe preadmission rejection after revocation.
            return Err("browser_service.outcome_unknown");
        }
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
                &context.workspace_id,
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
            if run.as_ref().is_some_and(|run| run.check(context).is_err()) {
                discard_staged_attachments_at(&attachment_store, &context.actor_id,
                    &staged_attachment_ids, staged_at_unix_ms);
                return Err("browser_service.outcome_unknown");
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

fn route_browser_call(
    app: &AppHandle,
    context: &YichenToolExecutionContext,
    handler_ref: &str,
    arguments: &Value,
    call_key: &str,
    run: Option<&NativeBeichenBrowserRun>,
) -> Result<(BrowserServiceAuthenticatedCaller, Value), &'static str> {
    let (arguments, surface) = requested_surface(arguments, handler_ref, run.is_some())?;
    let Some(run) = run else {
        return Ok((browser_service_caller(context, call_key)?, arguments));
    };
    run.check(context)?;
    let correlation = BrowserServiceOperationCorrelationRef::new(call_key.to_owned())
        .map_err(|_| "browser_service.authenticated_caller_invalid")?;
    let desktop = || BrowserServiceAuthenticatedCaller::from_local_adapter(BrowserServiceCallerAuthorityRef {
        authority_namespace: super::admission::BEICHEN_BROWSER_NAMESPACE.to_owned(),
        subject_ref: context.workspace_id.clone(),
        correlation_ref: correlation.clone(),
        generation: BrowserServiceGeneration::new(1).map_err(|_| "browser_service.authenticated_caller_invalid")?,
    });
    let sidebar = || BrowserServiceAuthenticatedCaller::from_conversation_adapter(
        run.conversation.clone(), correlation.clone(),
    );
    if handler_ref == ACQUIRE {
        let caller = if surface == Some(NativeBeichenBrowserSurface::Sidebar) { sidebar()? } else { desktop()? };
        return Ok((caller, arguments));
    }

    let lease: BrowserServiceLeaseRef = serde_json::from_value(arguments.get("lease")
        .cloned().ok_or("browser_service.tool_arguments_invalid")?)
        .map_err(|_| "browser_service.tool_arguments_invalid")?;
    let host = app.state::<BrowserServiceHost>();
    let identity = app.state::<DesktopIdentityState>();
    let runtime = host.existing_conversation_runtime(&identity)?.ok_or("browser_service.lease_unavailable")?;
    let belongs = |caller: &BrowserServiceAuthenticatedCaller| runtime.sessions.lease_belongs_to(caller.claim(), &lease)
        .map_err(|_| "browser_service.lease_unavailable");
    let sidebar = sidebar()?;
    let desktop = desktop()?;
    let caller = if belongs(&sidebar)? { sidebar } else if belongs(&desktop)? { desktop }
        else { return Err("browser_service.lease_unavailable"); };
    Ok((caller, arguments))
}

#[derive(Debug, PartialEq, Eq)]
enum NativeBeichenBrowserSurface { Desktop, Sidebar }

fn requested_surface(
    arguments: &Value, handler_ref: &str, native_run: bool,
) -> Result<(Value, Option<NativeBeichenBrowserSurface>), &'static str> {
    let mut arguments = arguments.clone();
    let surface = arguments.as_object_mut().ok_or("browser_service.tool_arguments_invalid")?.remove("surface");
    let surface = match surface.as_ref() {
        None => None,
        Some(_) if !native_run || handler_ref != ACQUIRE => return Err("browser_service.beichen_conversation_scope_required"),
        Some(Value::String(value)) if value == "desktop" => Some(NativeBeichenBrowserSurface::Desktop),
        Some(Value::String(value)) if value == "conversation_sidebar" => Some(NativeBeichenBrowserSurface::Sidebar),
        _ => return Err("browser_service.tool_arguments_invalid"),
    };
    Ok((arguments, surface))
}

fn project_artifacts(
    store: &ConversationAttachmentStore,
    person_id: &str,
    workspace_id: &str,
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
            let expires_at_unix_ms = artifact
                .receipt
                .provenance
                .produced_at_unix_ms
                .checked_add(BROWSER_CAPTURE_HANDOFF_TTL_MS)
                .ok_or("browser_service.artifact_egress_unavailable")?;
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
                    "owner_person_id": person_id,
                    "workspace_id": workspace_id,
                    "expires_at_unix_ms": expires_at_unix_ms,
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
        "browser_service.financial_policy_denied" | "browser_service.beichen_conversation_scope_required" => {
            return (ErrorCategory::Authorization, Retryability::Never);
        }
        "browser_service.recipe_not_configured" => {
            return (ErrorCategory::DependencyUnavailable, Retryability::Manual);
        }
        "browser_service.outcome_unknown"
        | "browser_service.previous_attempt_outcome_unknown"
        | "browser_service.chat_quota_reached"
        | "browser_service.stale_generation"
        | "browser_service.conversation_offer_unavailable"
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
    fn yichen_package_preserves_the_workbench_manifest_plus_one_native_presentation_tool() {
        let package = yichen_tool_package().expect("browser package");
        let mut tool_names = package
            .tools
            .iter()
            .map(|tool| {
                tool.tool_id
                    .strip_prefix("browser.service.")
                    .expect("browser tool namespace")
                    .to_owned()
            })
            .collect::<BTreeSet<_>>();
        assert!(tool_names.remove("browser_present"));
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
    fn native_beichen_surface_is_selectable_only_at_its_original_acquire_boundary() {
        let package = yichen_tool_package().unwrap();
        let acquire = package.tools.iter().find(|tool| tool.tool_id == "browser.service.browser_acquire").unwrap();
        let sidebar = json!({"intent":"visual_verification", "surface":"conversation_sidebar"});
        assert_eq!(acquire.input_schema["properties"]["surface"]["enum"], json!(["desktop", "conversation_sidebar"]));
        assert_eq!(acquire.input_schema["required"], json!(["intent"]));
        assert_eq!(requested_surface(&sidebar, ACQUIRE, true),
            Ok((json!({"intent":"visual_verification"}), Some(NativeBeichenBrowserSurface::Sidebar))));
        assert_eq!(requested_surface(&sidebar, ACQUIRE, false), Err("browser_service.beichen_conversation_scope_required"));
        assert_eq!(requested_surface(&sidebar, "browser_service.open", true), Err("browser_service.beichen_conversation_scope_required"));
        assert_eq!(requested_surface(&json!({"surface":"file"}), ACQUIRE, true), Err("browser_service.tool_arguments_invalid"));
        let manifest: BrowserPackageManifest = serde_json::from_str(include_str!(
            "../../../../../tool_packages/browser.service/manifest.json")).unwrap();
        let task = manifest.tools.iter().find(|tool| tool.handler_ref == ACQUIRE).unwrap();
        assert!(task.argument_schema["properties"].get("surface").is_none());
        assert_eq!(task.argument_schema["additionalProperties"], false);
    }

    #[test]
    fn native_beichen_queued_callback_loses_authority_when_its_run_retires() {
        let (lifetime, retirement) = NativeBeichenBrowserLifetime::bind();
        let (successor, _successor_retirement) = NativeBeichenBrowserLifetime::bind();
        let old_handler = {
            let lifetime = Arc::clone(&lifetime);
            move || lifetime.check()
        };
        assert_eq!(old_handler(), Ok(()));
        let already_queued_handler = old_handler.clone();
        drop(retirement);
        assert_eq!(already_queued_handler(), Err("browser_service.beichen_conversation_scope_retired"));
        assert_eq!(successor.check(), Ok(()));
    }

    #[test]
    fn all_registered_browser_tools_use_the_executor_confirmation_contract() {
        let package = yichen_tool_package().expect("browser package");
        assert_eq!(package.tools.len(), 17);
        for tool in package.tools {
            assert_eq!(tool.provider_module, BROWSER_PROVIDER_MODULE);
            assert_eq!(tool.workspace_scopes, [YichenToolWorkspaceScope::Personal]);
            assert_eq!(tool.identity_kinds, [YichenToolIdentityKind::FormalDevice]);
            let is_external_page_action = matches!(
                tool.tool_id.as_str(),
                "browser.service.browser_act" | "browser.service.browser_extract"
            );
            let is_offer = tool.tool_id == BEICHEN_BROWSER_PRESENT_TOOL;
            assert_eq!(
                yichen_tool_executor::requires_tool_confirmation(
                    &tool,
                    YichenToolCallOrigin::BeichenGateway,
                ),
                is_external_page_action || is_offer,
                "confirmation policy for {}",
                tool.tool_id
            );
            if is_external_page_action {
                assert_eq!(tool.side_effect, YichenToolSideEffect::External);
                assert_eq!(tool.risk, ConfirmationRisk::Consequential);
            } else if is_offer {
                assert_eq!(tool.side_effect, YichenToolSideEffect::Write);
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
    fn public_page_present_accepts_only_bound_page_refs_and_requires_a_native_run() {
        let request = json!({"lease":{"lease_ref":"lease-picked", "generation":1},
            "page":{"page_ref":"page-picked", "generation":1}, "document_generation":2});
        assert!(serde_json::from_value::<PresentPublicPageRequest>(request.clone()).is_ok());
        let mut redirected = request.clone();
        redirected["url"] = json!("https://example.com/");
        assert!(serde_json::from_value::<PresentPublicPageRequest>(redirected).is_err());
        let outcome = PresentPublicPage.execute(&execution_context(), &request);
        let YichenToolHandlerOutcome::Failed { error, .. } = outcome else { panic!("native conversation required"); };
        assert_eq!(error.code, "browser_service.beichen_conversation_scope_required");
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
            "workspace-01",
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
        let metadata = &attachments[0]["metadata"];
        assert_eq!(metadata["yichen_browser_service"], true);
        assert_eq!(metadata["owner_person_id"], "1".repeat(64));
        assert_eq!(metadata["workspace_id"], "workspace-01");
        assert_eq!(metadata["expires_at_unix_ms"], 1 + BROWSER_CAPTURE_HANDOFF_TTL_MS);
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
