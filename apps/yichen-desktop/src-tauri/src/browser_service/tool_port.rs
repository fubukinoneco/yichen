use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::AppHandle;
use yichen_contracts::{
    BROWSER_SERVICE_ACQUIRE_OPERATION, BROWSER_SERVICE_ACT_OPERATION,
    BROWSER_SERVICE_CANCEL_OPERATION, BROWSER_SERVICE_CAPTURE_OPERATION,
    BROWSER_SERVICE_CLOSE_OPERATION, BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
    BROWSER_SERVICE_EXTRACT_OPERATION, BROWSER_SERVICE_FIND_OPERATION,
    BROWSER_SERVICE_NAVIGATE_OPERATION, BROWSER_SERVICE_OBSERVE_OPERATION,
    BROWSER_SERVICE_OPEN_OPERATION, BROWSER_SERVICE_RECONCILE_OPERATION,
    BROWSER_SERVICE_REFRESH_OPERATION, BROWSER_SERVICE_RELEASE_OPERATION,
    BROWSER_SERVICE_STATUS_OPERATION, BROWSER_SERVICE_WAIT_OPERATION, BrowserServiceAcquireRequest,
    BrowserServiceActRequest, BrowserServiceArtifactKind, BrowserServiceArtifactReceipt,
    BrowserServiceArtifactRef, BrowserServiceCancelRequest, BrowserServiceCaptureRequest,
    BrowserServiceCloseRequest, BrowserServiceCommandPayload,
    BrowserServiceDomSourceFragmentRequest, BrowserServiceExtractRequest,
    BrowserServiceFindRequest, BrowserServiceNavigateRequest, BrowserServiceObserveRequest,
    BrowserServiceOpenRequest, BrowserServiceOperationCorrelationRef,
    BrowserServiceReconcileRequest, BrowserServiceRefreshRequest, BrowserServiceReleaseRequest,
    BrowserServiceRequestContext, BrowserServiceStatusRequest, BrowserServiceWaitRequest,
    CommandEnvelope, IdempotencyContext, TraceContext,
};

use crate::auth::DesktopIdentityState;
use crate::mode::DesktopModeState;

use super::artifacts::{
    BrowserArtifactError, BrowserArtifactMaterialized, MAX_ARTIFACT_ACK_RECEIPTS,
};
use super::host::HostAccessFailure;
use super::{
    BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice, BrowserServiceHost,
    BrowserServiceHostAuthorization,
};

/// One process-local invocation of a published BrowserService tool handler.
///
/// Authentication is deliberately not part of this value. A generic tool
/// host must pass an already-authenticated caller separately, so model-visible
/// JSON can never mint or replace BrowserService authority.
pub(crate) struct BrowserServiceToolInvocation {
    pub(crate) handler_ref: String,
    pub(crate) arguments: Value,
    pub(crate) trace: TraceContext,
    pub(crate) command_id: String,
    pub(crate) idempotency_key: Option<String>,
}

/// Process-local output of the standard tool port. `response` is the normal
/// JSON command response; materialized bytes never cross a serialized DTO or
/// expose a filesystem path. The operation is the authenticated caller claim
/// used by the command and by artifact egress validation.
pub(crate) struct BrowserServiceToolOutput {
    pub(crate) response: Value,
    pub(crate) operation: BrowserServiceOperationCorrelationRef,
    pub(crate) artifacts: Vec<BrowserServiceMaterializedArtifact>,
    pub(crate) artifact_egress_failures: Vec<BrowserServiceArtifactEgressFailure>,
}

pub(crate) enum BrowserServiceToolFailure {
    BeforeDispatch(&'static str),
    AfterDispatch(&'static str),
}

impl BrowserServiceToolFailure {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::BeforeDispatch(code) | Self::AfterDispatch(code) => code,
        }
    }
}

/// One process-local artifact payload attached to a tool result. It is not
/// serializable and can only be created after the store verifies the exact
/// immutable receipt supplied by the typed Host result.
pub(crate) struct BrowserServiceMaterializedArtifact {
    pub(crate) receipt: BrowserServiceArtifactReceipt,
    pub(crate) media_type: String,
    pub(crate) bytes: Vec<u8>,
}

/// A receipt that was intentionally not materialized because the process-local
/// egress budget was exceeded. The typed JSON response and this exact receipt
/// remain available to the caller, while the oversized bytes do not.
pub(crate) struct BrowserServiceArtifactEgressFailure {
    #[allow(
        dead_code,
        reason = "Retained exact bounded-egress receipt in the failure payload; unit coverage verifies preservation while the current production consumer reads the error code."
    )]
    pub(crate) receipt: BrowserServiceArtifactReceipt,
    pub(crate) code: &'static str,
}

const OBSERVATION_ARTIFACT_EGRESS_MAX_BYTES: u64 = 128 * 1_024;
const DOM_SOURCE_ARTIFACT_EGRESS_MAX_BYTES: u64 = 128 * 1_024;
const EXTRACTION_ARTIFACT_EGRESS_MAX_BYTES: u64 = 128 * 1_024;
const CAPTURE_ARTIFACT_EGRESS_MAX_BYTES: u64 = 8 * 1_024 * 1_024;

/// The complete handler set owned by the BrowserService standard tool port.
/// The package manifest must publish this set exactly, without adapter-local
/// aliases or dynamic operation names.
pub(crate) const STANDARD_TOOL_HANDLER_REFS: &[&str] = &[
    BROWSER_SERVICE_ACQUIRE_OPERATION,
    BROWSER_SERVICE_OPEN_OPERATION,
    BROWSER_SERVICE_OBSERVE_OPERATION,
    BROWSER_SERVICE_FIND_OPERATION,
    BROWSER_SERVICE_ACT_OPERATION,
    BROWSER_SERVICE_CAPTURE_OPERATION,
    BROWSER_SERVICE_RELEASE_OPERATION,
    BROWSER_SERVICE_STATUS_OPERATION,
    BROWSER_SERVICE_CANCEL_OPERATION,
    BROWSER_SERVICE_RECONCILE_OPERATION,
    BROWSER_SERVICE_NAVIGATE_OPERATION,
    BROWSER_SERVICE_REFRESH_OPERATION,
    BROWSER_SERVICE_WAIT_OPERATION,
    BROWSER_SERVICE_CLOSE_OPERATION,
    BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
    BROWSER_SERVICE_EXTRACT_OPERATION,
];

impl BrowserServiceHost {
    /// Dispatches one manifest-published tool through the same typed Host
    /// methods used by every local caller. The port injects caller authority
    /// and idempotency; model-visible arguments can provide neither.
    pub(crate) async fn invoke_standard_tool(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        caller: BrowserServiceAuthenticatedCaller,
        invocation: BrowserServiceToolInvocation,
    ) -> Result<BrowserServiceToolOutput, &'static str> {
        self.invoke_standard_tool_with_stage(app, identity, mode, caller, invocation)
            .await
            .map_err(BrowserServiceToolFailure::code)
    }

    pub(crate) async fn invoke_standard_tool_with_stage(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        caller: BrowserServiceAuthenticatedCaller,
        invocation: BrowserServiceToolInvocation,
    ) -> Result<BrowserServiceToolOutput, BrowserServiceToolFailure> {
        use BrowserServiceToolFailure::{AfterDispatch, BeforeDispatch};

        reject_reserved_arguments(&invocation.arguments).map_err(BeforeDispatch)?;
        let slice = slice_for_handler(&invocation.handler_ref)
            .ok_or(BeforeDispatch("browser_service.tool_handler_unknown"))?;
        if let Some(scope) = caller.conversation_scope() {
            scope.check_live(identity).map_err(BeforeDispatch)?;
            if slice == BrowserServiceCommandSlice::Extract
                || (slice == BrowserServiceCommandSlice::Acquire
                    && !matches!(invocation.arguments.get("intent").and_then(Value::as_str),
                        Some("structured_reading" | "visual_verification")))
            {
                return Err(BeforeDispatch("browser_service.conversation_capability_denied"));
            }
        }
        let handler_ref = invocation.handler_ref.clone();
        let operation = caller.claim().correlation_ref.clone();
        macro_rules! invoke {
            ($request:ty, $method:ident, app) => {{
                let (authorization, command) = self.prepare_standard_tool_command::<$request>(
                    identity, mode, caller, invocation, slice,
                ).map_err(BeforeDispatch)?;
                let response = encode_result(
                    self.$method(&authorization, app, identity, mode, command)
                        .await.map_err(AfterDispatch)?,
                ).map_err(AfterDispatch)?;
                finish_tool_output(
                    self,
                    identity,
                    mode,
                    &handler_ref,
                    operation.clone(),
                    response,
                ).map_err(AfterDispatch)
            }};
            ($request:ty, $method:ident, async) => {{
                let (authorization, command) = self.prepare_standard_tool_command::<$request>(
                    identity, mode, caller, invocation, slice,
                ).map_err(BeforeDispatch)?;
                let response = encode_result(
                    self.$method(&authorization, identity, mode, command)
                        .await.map_err(AfterDispatch)?,
                ).map_err(AfterDispatch)?;
                finish_tool_output(
                    self,
                    identity,
                    mode,
                    &handler_ref,
                    operation.clone(),
                    response,
                ).map_err(AfterDispatch)
            }};
            ($request:ty, $method:ident, sync) => {{
                let (authorization, command) = self.prepare_standard_tool_command::<$request>(
                    identity, mode, caller, invocation, slice,
                ).map_err(BeforeDispatch)?;
                let response =
                    encode_result(self.$method(&authorization, identity, mode, command)
                        .map_err(AfterDispatch)?).map_err(AfterDispatch)?;
                finish_tool_output(
                    self,
                    identity,
                    mode,
                    &handler_ref,
                    operation.clone(),
                    response,
                ).map_err(AfterDispatch)
            }};
        }

        match slice {
            BrowserServiceCommandSlice::Acquire => {
                invoke!(BrowserServiceAcquireRequest, acquire, app)
            }
            BrowserServiceCommandSlice::Open => invoke!(BrowserServiceOpenRequest, open, app),
            BrowserServiceCommandSlice::Observe => {
                invoke!(BrowserServiceObserveRequest, observe, app)
            }
            BrowserServiceCommandSlice::Find => invoke!(BrowserServiceFindRequest, find, app),
            BrowserServiceCommandSlice::Act => invoke!(BrowserServiceActRequest, act, app),
            BrowserServiceCommandSlice::Capture => {
                invoke!(BrowserServiceCaptureRequest, capture, app)
            }
            BrowserServiceCommandSlice::Release => {
                invoke!(BrowserServiceReleaseRequest, release, app)
            }
            BrowserServiceCommandSlice::Status => {
                invoke!(BrowserServiceStatusRequest, status, sync)
            }
            BrowserServiceCommandSlice::Cancel => {
                invoke!(BrowserServiceCancelRequest, cancel, async)
            }
            BrowserServiceCommandSlice::Reconcile => {
                invoke!(BrowserServiceReconcileRequest, reconcile, async)
            }
            BrowserServiceCommandSlice::Navigate => {
                invoke!(BrowserServiceNavigateRequest, navigate, app)
            }
            BrowserServiceCommandSlice::Refresh => {
                invoke!(BrowserServiceRefreshRequest, refresh, app)
            }
            BrowserServiceCommandSlice::Wait => invoke!(BrowserServiceWaitRequest, wait, app),
            BrowserServiceCommandSlice::Close => invoke!(BrowserServiceCloseRequest, close, app),
            BrowserServiceCommandSlice::DomSourceFragment => {
                invoke!(
                    BrowserServiceDomSourceFragmentRequest,
                    dom_source_fragment,
                    app
                )
            }
            BrowserServiceCommandSlice::Extract => {
                invoke!(BrowserServiceExtractRequest, extract, app)
            }
        }
    }

    /// Trusted process-local transfer acknowledgement. The standard tool host
    /// must call this only after durable ingestion of every attached payload;
    /// no model-visible handler or serialized DTO exposes this port.
    pub(crate) fn acknowledge_standard_tool_artifacts(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        operation: BrowserServiceOperationCorrelationRef,
        receipts: &[BrowserServiceArtifactReceipt],
    ) -> Result<(), &'static str> {
        validate_standard_tool_artifact_ack(&operation, receipts)?;
        let runtime = self
            .current_runtime(identity, mode)
            .map_err(tool_access_failure)?;
        runtime
            .artifacts
            .acknowledge(&operation, receipts)
            .map_err(artifact_ack_failure)
    }

    /// Releases every lease owned by one already-authenticated tool caller.
    /// This is the task-lifecycle counterpart of the model-visible
    /// `browser_release` tool and is never exposed as a serialized command.
    pub(crate) async fn release_standard_tool_owner(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        caller: BrowserServiceAuthenticatedCaller,
    ) -> Result<usize, &'static str> {
        let runtime = self
            .current_runtime(identity, mode)
            .map_err(tool_access_failure)?;
        self.release_tool_owner(app, &runtime, caller).await
    }

    pub(crate) async fn release_conversation_tool_owner(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        caller: BrowserServiceAuthenticatedCaller,
    ) -> Result<usize, &'static str> {
        let scope = caller.conversation_scope()
            .ok_or("browser_service.conversation_scope_required")?.clone();
        scope.check_live(identity)?;
        let Some(runtime) = self.existing_conversation_runtime(identity)? else {
            return Ok(0);
        };
        runtime.page_offers.retire(&scope)?;
        crate::browser::chat_scoped::emit_public_page_offers_changed(app);
        let released = self.release_tool_owner(app, &runtime, caller).await?;
        // A failed open may be retained by the surface owner before it ever
        // acquired a lease page. Deletion must settle those exact children too.
        for id in runtime.surfaces.conversation_surface_ids(&scope)? {
            super::navigation::close_surface_confirmed(app, &runtime.surfaces, &id).await
                .map_err(|_| "browser_service.surface_cleanup_required")?;
        }
        Ok(released)
    }

    async fn release_tool_owner(
        &self,
        app: &AppHandle,
        runtime: &super::host::PersonRuntime,
        caller: BrowserServiceAuthenticatedCaller,
    ) -> Result<usize, &'static str> {
        let claim = caller.claim().clone();
        let authorization = runtime
            .admission
            .issue(caller, BrowserServiceCommandSlice::Release);
        let admitted = runtime
            .admission
            .admit(&authorization, &claim, BrowserServiceCommandSlice::Release)
            .map_err(|_| "browser_service.host_authorization_invalid")?;
        super::navigation::release_owner(app, &runtime.surfaces, &runtime.sessions, &admitted)
            .await
            .map(|released| released.len())
            .map_err(|_| "browser_service.surface_cleanup_required")
    }

    fn prepare_standard_tool_command<T>(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        caller: BrowserServiceAuthenticatedCaller,
        invocation: BrowserServiceToolInvocation,
        command_slice: BrowserServiceCommandSlice,
    ) -> Result<(BrowserServiceHostAuthorization, CommandEnvelope<T>), &'static str>
    where
        T: BrowserServiceCommandPayload + DeserializeOwned + Serialize,
    {
        if invocation.handler_ref != T::OPERATION {
            return Err("browser_service.tool_handler_mismatch");
        }
        let context = BrowserServiceRequestContext::current(caller.claim().clone());
        let command = build_command::<T>(&invocation, context)?;
        let authorization = self
            .admit_caller(identity, mode, caller, command_slice)
            .map_err(tool_access_failure)?;
        Ok((authorization, command))
    }
}

fn tool_access_failure(failure: HostAccessFailure) -> &'static str {
    match failure {
        HostAccessFailure::AuthenticationRequired => "browser_service.tool_authentication_required",
        HostAccessFailure::UserAuthorizationRequired => {
            "browser_service.tool_user_authorization_required"
        }
        HostAccessFailure::BackendUnavailable => "browser_service.tool_backend_unavailable",
    }
}

fn build_command<T>(
    invocation: &BrowserServiceToolInvocation,
    context: BrowserServiceRequestContext,
) -> Result<CommandEnvelope<T>, &'static str>
where
    T: BrowserServiceCommandPayload + DeserializeOwned + Serialize,
{
    let mut object = match invocation.arguments.clone() {
        Value::Object(object) => object,
        _ => return Err("browser_service.tool_arguments_invalid"),
    };
    object.insert(
        "context".to_owned(),
        serde_json::to_value(context).map_err(|_| "browser_service.tool_context_unavailable")?,
    );
    let payload: T = serde_json::from_value(Value::Object(object))
        .map_err(|_| "browser_service.tool_arguments_invalid")?;
    let mut command = CommandEnvelope::new(
        invocation.trace.clone(),
        invocation.command_id.clone(),
        T::OPERATION,
        payload,
    )
    .map_err(|_| "browser_service.tool_invocation_invalid")?;

    if T::REQUIRES_IDEMPOTENCY {
        let key = invocation
            .idempotency_key
            .as_deref()
            .ok_or("browser_service.tool_idempotency_required")?;
        let fingerprint = payload_fingerprint(&command.payload)?;
        let idempotency = IdempotencyContext::new(key, fingerprint, T::OPERATION)
            .map_err(|_| "browser_service.tool_idempotency_invalid")?;
        command = command
            .with_idempotency(idempotency)
            .map_err(|_| "browser_service.tool_idempotency_invalid")?;
    }
    Ok(command)
}

fn payload_fingerprint<T: Serialize>(payload: &T) -> Result<String, &'static str> {
    // This is intentionally the exact digest algorithm consumed by the Host
    // idempotency store. Re-canonicalizing through Value would reorder typed
    // struct fields and cause a valid tool request to fail closed as a
    // fingerprint mismatch.
    let bytes =
        serde_json::to_vec(payload).map_err(|_| "browser_service.tool_fingerprint_unavailable")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn reject_reserved_arguments(arguments: &Value) -> Result<(), &'static str> {
    fn reserved(key: &str) -> bool {
        let normalized: String = key
            .bytes()
            .filter(|byte| byte.is_ascii_alphanumeric())
            .map(|byte| byte.to_ascii_lowercase() as char)
            .collect();
        matches!(
            normalized.as_str(),
            "context"
                | "caller"
                | "authority"
                | "authorization"
                | "identity"
                | "identityref"
                | "person"
                | "personid"
                | "device"
                | "deviceid"
                | "profile"
                | "profilepath"
                | "browserprofile"
                | "browserprofilepath"
                | "cookie"
                | "cookies"
                | "path"
                | "storage"
                | "storagepath"
                | "dataroot"
                | "trace"
                | "commandid"
                | "idempotency"
                | "idempotencykey"
                | "requestfingerprint"
                | "rawjs"
                | "javascript"
                | "script"
                | "backend"
                | "cdp"
                | "com"
                | "hwnd"
                | "process"
                | "processid"
                | "webview2"
        )
    }

    fn visit(value: &Value) -> bool {
        match value {
            Value::Object(object) => object
                .iter()
                .any(|(key, value)| reserved(key) || visit(value)),
            Value::Array(values) => values.iter().any(visit),
            _ => false,
        }
    }

    if !arguments.is_object() {
        return Err("browser_service.tool_arguments_invalid");
    }
    if visit(arguments) {
        return Err("browser_service.tool_arguments_reserved");
    }
    Ok(())
}

fn slice_for_handler(handler_ref: &str) -> Option<BrowserServiceCommandSlice> {
    Some(match handler_ref {
        BROWSER_SERVICE_ACQUIRE_OPERATION => BrowserServiceCommandSlice::Acquire,
        BROWSER_SERVICE_RELEASE_OPERATION => BrowserServiceCommandSlice::Release,
        BROWSER_SERVICE_STATUS_OPERATION => BrowserServiceCommandSlice::Status,
        BROWSER_SERVICE_RECONCILE_OPERATION => BrowserServiceCommandSlice::Reconcile,
        BROWSER_SERVICE_CANCEL_OPERATION => BrowserServiceCommandSlice::Cancel,
        BROWSER_SERVICE_OPEN_OPERATION => BrowserServiceCommandSlice::Open,
        BROWSER_SERVICE_CLOSE_OPERATION => BrowserServiceCommandSlice::Close,
        BROWSER_SERVICE_NAVIGATE_OPERATION => BrowserServiceCommandSlice::Navigate,
        BROWSER_SERVICE_REFRESH_OPERATION => BrowserServiceCommandSlice::Refresh,
        BROWSER_SERVICE_WAIT_OPERATION => BrowserServiceCommandSlice::Wait,
        BROWSER_SERVICE_OBSERVE_OPERATION => BrowserServiceCommandSlice::Observe,
        BROWSER_SERVICE_FIND_OPERATION => BrowserServiceCommandSlice::Find,
        BROWSER_SERVICE_ACT_OPERATION => BrowserServiceCommandSlice::Act,
        BROWSER_SERVICE_CAPTURE_OPERATION => BrowserServiceCommandSlice::Capture,
        BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION => {
            BrowserServiceCommandSlice::DomSourceFragment
        }
        BROWSER_SERVICE_EXTRACT_OPERATION => BrowserServiceCommandSlice::Extract,
        _ => return None,
    })
}

fn encode_result<T: Serialize>(result: T) -> Result<Value, &'static str> {
    serde_json::to_value(result).map_err(|_| "browser_service.tool_result_unavailable")
}

fn finish_tool_output(
    host: &BrowserServiceHost,
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    handler_ref: &str,
    operation: BrowserServiceOperationCorrelationRef,
    response: Value,
) -> Result<BrowserServiceToolOutput, &'static str> {
    let (artifacts, artifact_egress_failures) =
        match artifact_receipts_for_handler(handler_ref, &response)? {
            None => (Vec::new(), Vec::new()),
            Some(receipts) => {
                let kind = artifact_kind_for_handler(handler_ref)
                    .ok_or("browser_service.artifact_egress_handler_invalid")?;
                let mut pending = Vec::new();
                let mut failures = Vec::new();
                for receipt in receipts {
                    validate_egress_receipt(&receipt, kind, &operation)?;
                    if let Some(code) = artifact_egress_size_failure(&receipt, kind) {
                        failures.push(BrowserServiceArtifactEgressFailure { receipt, code });
                        continue;
                    }
                    pending.push(receipt);
                }
                if pending.is_empty() {
                    (Vec::new(), failures)
                } else {
                    let runtime = host
                        .current_runtime(identity, mode)
                        .map_err(|_| "browser_service.artifact_egress_unavailable")?;
                    return Ok(finish_materialized_tool_output(
                        response,
                        operation,
                        pending,
                        failures,
                        |receipt| runtime.artifacts.materialize(receipt),
                    ));
                }
            }
        };

    Ok(BrowserServiceToolOutput {
        response,
        operation,
        artifacts,
        artifact_egress_failures,
    })
}

fn finish_materialized_tool_output<F>(
    response: Value,
    operation: BrowserServiceOperationCorrelationRef,
    receipts: Vec<BrowserServiceArtifactReceipt>,
    mut failures: Vec<BrowserServiceArtifactEgressFailure>,
    mut materialize: F,
) -> BrowserServiceToolOutput
where
    F: FnMut(
        &BrowserServiceArtifactReceipt,
    ) -> Result<BrowserArtifactMaterialized, BrowserArtifactError>,
{
    let mut artifacts = Vec::new();
    for receipt in receipts {
        let materialized = materialize(&receipt);
        match materialized_tool_artifact(receipt, materialized) {
            Ok(artifact) => artifacts.push(artifact),
            Err(failure) => failures.push(*failure),
        }
    }
    if !failures.is_empty() {
        artifacts.clear();
    }
    BrowserServiceToolOutput {
        response,
        operation,
        artifacts,
        artifact_egress_failures: failures,
    }
}

fn materialized_tool_artifact(
    receipt: BrowserServiceArtifactReceipt,
    materialized: Result<BrowserArtifactMaterialized, BrowserArtifactError>,
) -> Result<BrowserServiceMaterializedArtifact, Box<BrowserServiceArtifactEgressFailure>> {
    match materialized {
        Ok(materialized) if materialized.receipt == receipt => {
            Ok(BrowserServiceMaterializedArtifact {
                receipt,
                media_type: materialized.media_type,
                bytes: materialized.bytes,
            })
        }
        Ok(_) => Err(Box::new(BrowserServiceArtifactEgressFailure {
            receipt,
            code: "browser_service.artifact_egress_scope_mismatch",
        })),
        Err(error) => Err(Box::new(BrowserServiceArtifactEgressFailure {
            receipt,
            code: artifact_egress_failure(error),
        })),
    }
}

fn artifact_egress_limit(kind: BrowserServiceArtifactKind) -> u64 {
    match kind {
        BrowserServiceArtifactKind::Observation => OBSERVATION_ARTIFACT_EGRESS_MAX_BYTES,
        BrowserServiceArtifactKind::Capture => CAPTURE_ARTIFACT_EGRESS_MAX_BYTES,
        BrowserServiceArtifactKind::DomSource => DOM_SOURCE_ARTIFACT_EGRESS_MAX_BYTES,
        BrowserServiceArtifactKind::Extraction => EXTRACTION_ARTIFACT_EGRESS_MAX_BYTES,
    }
}

fn artifact_egress_size_failure(
    receipt: &BrowserServiceArtifactReceipt,
    kind: BrowserServiceArtifactKind,
) -> Option<&'static str> {
    (receipt.byte_length > artifact_egress_limit(kind))
        .then_some("browser_service.artifact_egress_too_large")
}

fn artifact_kind_for_handler(handler_ref: &str) -> Option<BrowserServiceArtifactKind> {
    Some(match handler_ref {
        BROWSER_SERVICE_OBSERVE_OPERATION => BrowserServiceArtifactKind::Observation,
        BROWSER_SERVICE_CAPTURE_OPERATION => BrowserServiceArtifactKind::Capture,
        BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION => BrowserServiceArtifactKind::DomSource,
        BROWSER_SERVICE_EXTRACT_OPERATION => BrowserServiceArtifactKind::Extraction,
        _ => return None,
    })
}

fn artifact_receipts_for_handler(
    handler_ref: &str,
    response: &Value,
) -> Result<Option<Vec<BrowserServiceArtifactReceipt>>, &'static str> {
    let Some(kind) = artifact_kind_for_handler(handler_ref) else {
        return Ok(None);
    };
    let Some(outcome) = response.get("outcome") else {
        return Err("browser_service.tool_result_unavailable");
    };
    // A typed command envelope can be transport-successful while its domain
    // disposition is cancelled, timed out, or outcome-unknown. Such recipe
    // results may still carry a canonical extraction artifact, so only the
    // presence of typed data, not the outer status/disposition, gates egress.
    let Some(data) = outcome.get("data") else {
        return Ok(None);
    };
    let context = data
        .get("context")
        .ok_or("browser_service.tool_result_unavailable")?;
    let artifact_refs = match context.get("artifact_refs") {
        None => Vec::new(),
        Some(value) => serde_json::from_value::<Vec<BrowserServiceArtifactRef>>(value.clone())
            .map_err(|_| "browser_service.artifact_egress_binding_invalid")?,
    };
    let artifact_value = match kind {
        BrowserServiceArtifactKind::Observation => data
            .get("observation")
            .and_then(|observation| observation.get("artifact")),
        BrowserServiceArtifactKind::Capture
        | BrowserServiceArtifactKind::DomSource
        | BrowserServiceArtifactKind::Extraction => data.get("artifact"),
    };
    let Some(artifact_value) = artifact_value else {
        if artifact_refs.is_empty() {
            return Ok(None);
        }
        return Err("browser_service.artifact_egress_receipt_missing");
    };
    let receipt = serde_json::from_value::<BrowserServiceArtifactReceipt>(artifact_value.clone())
        .map_err(|_| "browser_service.artifact_egress_receipt_invalid")?;
    if artifact_refs.as_slice() != std::slice::from_ref(&receipt.artifact_ref) {
        return Err("browser_service.artifact_egress_binding_invalid");
    }
    Ok(Some(vec![receipt]))
}

fn validate_egress_receipt(
    receipt: &BrowserServiceArtifactReceipt,
    expected_kind: BrowserServiceArtifactKind,
    operation: &BrowserServiceOperationCorrelationRef,
) -> Result<(), &'static str> {
    receipt
        .validate()
        .map_err(|_| "browser_service.artifact_egress_receipt_invalid")?;
    if receipt.kind != expected_kind {
        return Err("browser_service.artifact_egress_kind_invalid");
    }
    if receipt.provenance.operation != *operation {
        return Err("browser_service.artifact_egress_scope_mismatch");
    }
    Ok(())
}

fn validate_standard_tool_artifact_ack(
    operation: &BrowserServiceOperationCorrelationRef,
    receipts: &[BrowserServiceArtifactReceipt],
) -> Result<(), &'static str> {
    operation
        .validate()
        .map_err(|_| "browser_service.artifact_ack_operation_invalid")?;
    if receipts.len() > MAX_ARTIFACT_ACK_RECEIPTS {
        return Err("browser_service.artifact_ack_limit_exceeded");
    }
    let mut artifact_refs = std::collections::BTreeSet::new();
    for receipt in receipts {
        receipt
            .validate()
            .map_err(|_| "browser_service.artifact_ack_receipt_invalid")?;
        if receipt.provenance.operation != *operation
            || !artifact_refs.insert(receipt.artifact_ref.as_str())
        {
            return Err("browser_service.artifact_ack_scope_mismatch");
        }
    }
    Ok(())
}

fn artifact_egress_failure(error: BrowserArtifactError) -> &'static str {
    match error {
        BrowserArtifactError::FinancialPolicyDenied => "browser_service.financial_policy_denied",
        BrowserArtifactError::ScopeMismatch => "browser_service.artifact_egress_scope_mismatch",
        BrowserArtifactError::CorruptArtifact => "browser_service.artifact_egress_corrupt",
        BrowserArtifactError::InvalidContent => "browser_service.artifact_egress_invalid",
        BrowserArtifactError::StorageUnavailable => "browser_service.artifact_egress_unavailable",
        BrowserArtifactError::QuotaExceeded => "browser_service.artifact_quota_exceeded",
    }
}

fn artifact_ack_failure(error: BrowserArtifactError) -> &'static str {
    match error {
        BrowserArtifactError::FinancialPolicyDenied => "browser_service.financial_policy_denied",
        BrowserArtifactError::ScopeMismatch => "browser_service.artifact_ack_scope_mismatch",
        BrowserArtifactError::CorruptArtifact => "browser_service.artifact_ack_corrupt",
        BrowserArtifactError::InvalidContent => "browser_service.artifact_ack_invalid",
        BrowserArtifactError::StorageUnavailable => "browser_service.artifact_ack_unavailable",
        BrowserArtifactError::QuotaExceeded => "browser_service.artifact_quota_exceeded",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Map, json};
    use yichen_contracts::{
        BrowserServiceAcquireRequest, BrowserServiceCallerAuthorityRef, BrowserServiceGeneration,
        BrowserServiceOperationCorrelationRef, BrowserServiceRequestContext,
    };

    use super::*;

    const IDEMPOTENCY_KEY: &str = "0123456789abcdef0123456789abcdef";

    fn invocation(handler_ref: &str, arguments: Value) -> BrowserServiceToolInvocation {
        BrowserServiceToolInvocation {
            handler_ref: handler_ref.to_owned(),
            arguments,
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            command_id: "browser-tool-command-01".to_owned(),
            idempotency_key: Some(IDEMPOTENCY_KEY.to_owned()),
        }
    }

    fn context() -> BrowserServiceRequestContext {
        BrowserServiceRequestContext::current(BrowserServiceCallerAuthorityRef {
            authority_namespace: "generic.tool_host".to_owned(),
            subject_ref: "subject-a".to_owned(),
            correlation_ref: BrowserServiceOperationCorrelationRef::new("workflow-a")
                .expect("correlation"),
            generation: BrowserServiceGeneration::new(1).expect("generation"),
        })
    }

    fn artifact_receipt(
        kind: BrowserServiceArtifactKind,
        operation: &str,
    ) -> BrowserServiceArtifactReceipt {
        BrowserServiceArtifactReceipt {
            artifact_ref: BrowserServiceArtifactRef::new(format!(
                "browser-artifact-test-{}",
                operation.replace('_', "-")
            ))
            .expect("artifact ref"),
            kind,
            content_digest: yichen_contracts::BrowserServiceContentDigest::new("a".repeat(64))
                .expect("content digest"),
            byte_length: 1,
            provenance: yichen_contracts::BrowserServiceArtifactProvenance {
                operation: BrowserServiceOperationCorrelationRef::new(operation)
                    .expect("operation"),
                page: yichen_contracts::BrowserServicePageRef {
                    page_ref: yichen_contracts::BrowserServicePageId::new("page-test")
                        .expect("page"),
                    generation: BrowserServiceGeneration::new(1).expect("page generation"),
                },
                document_generation: BrowserServiceGeneration::new(2).expect("document generation"),
                final_url: yichen_contracts::BrowserServiceHttpUrl::new("https://example.com/")
                    .expect("URL"),
                document_digest: yichen_contracts::BrowserServiceContentDigest::new("b".repeat(64))
                    .expect("document digest"),
                produced_at_unix_ms: 1,
            },
        }
    }

    fn response_with_artifact(handler_ref: &str, receipt: &BrowserServiceArtifactReceipt) -> Value {
        let artifact_ref = &receipt.artifact_ref;
        let data = if handler_ref == BROWSER_SERVICE_OBSERVE_OPERATION {
            json!({
                "context": { "artifact_refs": [artifact_ref] },
                "observation": { "artifact": receipt }
            })
        } else {
            json!({
                "context": { "artifact_refs": [artifact_ref] },
                "artifact": receipt
            })
        };
        json!({"outcome": {"status": "succeeded", "data": data}})
    }

    #[test]
    fn model_arguments_cannot_supply_private_or_host_owned_fields() {
        for field in [
            "context",
            "caller",
            "identity",
            "person_id",
            "profile",
            "profile_path",
            "cookie",
            "path",
            "idempotency_key",
            "raw_js",
            "javascript",
            "script",
            "cdp",
            "com",
            "hwnd",
            "webview2",
            "process",
        ] {
            let mut nested = Map::new();
            nested.insert(field.to_owned(), json!("forged"));
            let mut arguments = Map::new();
            arguments.insert("nested".to_owned(), Value::Object(nested));
            assert_eq!(
                reject_reserved_arguments(&Value::Object(arguments)),
                Err("browser_service.tool_arguments_reserved"),
                "field {field} must remain host-owned"
            );
        }
    }

    #[test]
    fn unknown_handler_has_no_dynamic_fallback() {
        assert_eq!(slice_for_handler("browser_service.execute_anything"), None);
    }

    #[test]
    fn mutating_operation_requires_a_trusted_idempotency_key() {
        let mut invocation = invocation(
            BROWSER_SERVICE_ACQUIRE_OPERATION,
            json!({ "intent": "structured_reading" }),
        );
        invocation.idempotency_key = None;

        assert_eq!(
            build_command::<BrowserServiceAcquireRequest>(&invocation, context()),
            Err("browser_service.tool_idempotency_required")
        );
    }

    #[test]
    fn injected_context_and_payload_have_a_stable_fingerprint() {
        let invocation = invocation(
            BROWSER_SERVICE_ACQUIRE_OPERATION,
            json!({ "intent": "structured_reading" }),
        );
        let first = build_command::<BrowserServiceAcquireRequest>(&invocation, context())
            .expect("first command");
        let second = build_command::<BrowserServiceAcquireRequest>(&invocation, context())
            .expect("second command");

        assert_eq!(first.payload.context.caller, second.payload.context.caller);
        assert_eq!(first.idempotency, second.idempotency);
        assert_eq!(first.command, BROWSER_SERVICE_ACQUIRE_OPERATION);
        let host_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&first.payload).expect("host payload bytes"))
        );
        assert_eq!(
            first
                .idempotency
                .as_ref()
                .expect("write idempotency")
                .request_fingerprint,
            host_digest
        );
    }

    #[test]
    fn non_idempotent_read_does_not_create_a_second_lifecycle() {
        let invocation = invocation(
            BROWSER_SERVICE_STATUS_OPERATION,
            json!({ "lease": { "lease_ref": "lease-a", "generation": 1 } }),
        );
        let command = build_command::<BrowserServiceStatusRequest>(&invocation, context())
            .expect("status command");

        assert_eq!(command.idempotency, None);
    }

    #[test]
    fn artifact_receipt_extraction_covers_all_materialized_handlers() {
        for (handler_ref, kind) in [
            (
                BROWSER_SERVICE_OBSERVE_OPERATION,
                BrowserServiceArtifactKind::Observation,
            ),
            (
                BROWSER_SERVICE_CAPTURE_OPERATION,
                BrowserServiceArtifactKind::Capture,
            ),
            (
                BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
                BrowserServiceArtifactKind::DomSource,
            ),
            (
                BROWSER_SERVICE_EXTRACT_OPERATION,
                BrowserServiceArtifactKind::Extraction,
            ),
        ] {
            let receipt = artifact_receipt(kind, "caller-operation");
            let response = response_with_artifact(handler_ref, &receipt);
            let extracted = artifact_receipts_for_handler(handler_ref, &response)
                .expect("receipt extraction")
                .expect("receipt");
            assert_eq!(extracted, vec![receipt]);
        }
    }

    #[test]
    fn artifact_egress_rejects_foreign_caller_or_wrong_kind() {
        let receipt = artifact_receipt(BrowserServiceArtifactKind::Capture, "caller-operation-a");
        let foreign_operation = BrowserServiceOperationCorrelationRef::new("caller-operation-b")
            .expect("foreign operation");
        assert_eq!(
            validate_egress_receipt(
                &receipt,
                BrowserServiceArtifactKind::Capture,
                &foreign_operation,
            ),
            Err("browser_service.artifact_egress_scope_mismatch")
        );
        let operation =
            BrowserServiceOperationCorrelationRef::new("caller-operation-a").expect("operation");
        assert_eq!(
            validate_egress_receipt(
                &receipt,
                BrowserServiceArtifactKind::Observation,
                &operation,
            ),
            Err("browser_service.artifact_egress_kind_invalid")
        );
    }

    #[test]
    fn artifact_ack_requires_the_exact_operation_and_enforces_its_batch_limit() {
        let operation =
            BrowserServiceOperationCorrelationRef::new("ack-operation").expect("operation");
        let receipt = artifact_receipt(BrowserServiceArtifactKind::Capture, "ack-operation");
        assert_eq!(
            validate_standard_tool_artifact_ack(&operation, std::slice::from_ref(&receipt)),
            Ok(())
        );

        let foreign =
            BrowserServiceOperationCorrelationRef::new("ack-operation-foreign").expect("foreign");
        assert_eq!(
            validate_standard_tool_artifact_ack(&foreign, std::slice::from_ref(&receipt)),
            Err("browser_service.artifact_ack_scope_mismatch")
        );
        assert_eq!(
            validate_standard_tool_artifact_ack(
                &operation,
                &vec![receipt; MAX_ARTIFACT_ACK_RECEIPTS + 1],
            ),
            Err("browser_service.artifact_ack_limit_exceeded")
        );
        assert_eq!(
            artifact_egress_failure(BrowserArtifactError::QuotaExceeded),
            "browser_service.artifact_quota_exceeded"
        );
    }

    #[test]
    fn replay_after_ack_keeps_business_response_and_exact_missing_receipt_failure() {
        let operation =
            BrowserServiceOperationCorrelationRef::new("replay-after-ack").expect("operation");
        let receipt = artifact_receipt(BrowserServiceArtifactKind::Observation, "replay-after-ack");
        let response = response_with_artifact(BROWSER_SERVICE_OBSERVE_OPERATION, &receipt);
        let output = finish_materialized_tool_output(
            response.clone(),
            operation,
            vec![receipt.clone()],
            Vec::new(),
            |_| Err(BrowserArtifactError::StorageUnavailable),
        );

        assert_eq!(output.response, response);
        assert!(output.artifacts.is_empty());
        assert_eq!(output.artifact_egress_failures.len(), 1);
        assert_eq!(output.artifact_egress_failures[0].receipt, receipt);
        assert_eq!(
            output.artifact_egress_failures[0].code,
            "browser_service.artifact_egress_unavailable"
        );
    }

    #[test]
    fn oversized_artifact_keeps_receipt_out_of_the_byte_attachment() {
        let mut receipt = artifact_receipt(BrowserServiceArtifactKind::Extraction, "large");
        receipt.byte_length = EXTRACTION_ARTIFACT_EGRESS_MAX_BYTES + 1;
        assert_eq!(
            artifact_egress_size_failure(&receipt, BrowserServiceArtifactKind::Extraction),
            Some("browser_service.artifact_egress_too_large")
        );

        receipt.byte_length = EXTRACTION_ARTIFACT_EGRESS_MAX_BYTES;
        assert_eq!(
            artifact_egress_size_failure(&receipt, BrowserServiceArtifactKind::Extraction),
            None
        );
    }

    #[test]
    fn ordinary_result_has_no_materialized_attachments() {
        let response = json!({
            "outcome": {
                "status": "failed",
                "error": {"code": "browser_service.user_authorization_required"}
            }
        });
        for handler_ref in [
            BROWSER_SERVICE_OBSERVE_OPERATION,
            BROWSER_SERVICE_CAPTURE_OPERATION,
            BROWSER_SERVICE_DOM_SOURCE_FRAGMENT_OPERATION,
            BROWSER_SERVICE_EXTRACT_OPERATION,
            BROWSER_SERVICE_STATUS_OPERATION,
        ] {
            assert_eq!(
                artifact_receipts_for_handler(handler_ref, &response),
                Ok(None),
                "business rejection must not become an egress failure"
            );
        }
    }

    #[test]
    fn operation_to_slice_mapping_is_total_and_unique() {
        let handlers: BTreeSet<_> = STANDARD_TOOL_HANDLER_REFS.iter().copied().collect();
        let slices: BTreeSet<_> = STANDARD_TOOL_HANDLER_REFS
            .iter()
            .map(|handler| format!("{:?}", slice_for_handler(handler).expect("known handler")))
            .collect();
        assert_eq!(handlers.len(), STANDARD_TOOL_HANDLER_REFS.len());
        assert_eq!(slices.len(), STANDARD_TOOL_HANDLER_REFS.len());
        assert!(
            handlers
                .iter()
                .all(|handler| slice_for_handler(handler).is_some())
        );
    }

    #[test]
    fn package_manifest_publishes_exactly_the_owned_handler_set() {
        let manifest: Value = serde_json::from_str(include_str!(
            "../../../../../tool_packages/browser.service/manifest.json"
        ))
        .expect("manifest JSON");
        let handlers: BTreeSet<_> = manifest["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| {
                tool["handler_ref"]
                    .as_str()
                    .expect("handler_ref")
                    .to_owned()
            })
            .collect();
        let expected: BTreeSet<_> = STANDARD_TOOL_HANDLER_REFS
            .iter()
            .map(|handler| (*handler).to_owned())
            .collect();

        assert_eq!(handlers, expected);
    }
}
