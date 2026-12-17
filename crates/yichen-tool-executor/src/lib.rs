#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    BrowserServiceAction, ConfirmationBinding, ConfirmationRisk, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, Retryability, YichenToolAuditOutcome, YichenToolAuditRecord,
    YichenToolCallOrigin, YichenToolCallRequest, YichenToolCallResult, YichenToolCallStatus,
    YichenToolConfirmationPolicy, YichenToolConfirmationRequest, YichenToolDefinition,
    YichenToolExecutionMode, YichenToolIdentityKind, YichenToolWorkspaceScope,
};
use yichen_tool_registry::{
    ToolRegistryErrorKind, YichenToolCallerPrincipal, YichenToolRegistry,
    YichenToolVisibilityContext,
};

const CONFIRMATION_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutorErrorKind {
    InvalidHandler,
    DuplicateHandler,
    RandomUnavailable,
    ClockUnavailable,
}

pub struct ToolExecutorError {
    kind: ToolExecutorErrorKind,
}

impl ToolExecutorError {
    const fn new(kind: ToolExecutorErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ToolExecutorErrorKind {
        self.kind
    }
}

impl fmt::Debug for ToolExecutorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolExecutorError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ToolExecutorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen tool executor error: {:?}", self.kind)
    }
}

impl std::error::Error for ToolExecutorError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolAuditWriteError;

pub trait YichenToolAuditPort {
    fn append(&mut self, record: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError>;
}

pub trait YichenToolClockPort {
    fn now_unix_ms(&self) -> Result<u64, ToolExecutorError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemToolClock;

impl YichenToolClockPort for SystemToolClock {
    fn now_unix_ms(&self) -> Result<u64, ToolExecutorError> {
        let duration = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ToolExecutorError::new(ToolExecutorErrorKind::ClockUnavailable))?;
        u64::try_from(duration.as_millis())
            .map_err(|_| ToolExecutorError::new(ToolExecutorErrorKind::ClockUnavailable))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YichenToolExecutionContext {
    pub actor_id: String,
    pub workspace_id: String,
    pub caller_principal: YichenToolCallerPrincipal,
    /// Stable identity of one logical tool call. Retries of the same call keep
    /// this value; distinct calls must not share it.
    pub call_id: String,
    pub trace_id: String,
    pub deadline_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YichenToolHandlerOutcome {
    Succeeded(Value),
    TaskAccepted(String),
    Failed {
        status: YichenToolCallStatus,
        error: ErrorEnvelope,
    },
}

pub trait YichenToolHandler: Send + Sync {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome;
}

#[derive(Clone)]
struct PendingConfirmation {
    binding: ConfirmationBinding,
    fingerprint: String,
    expires_at_unix_ms: u64,
}

struct AuditResultContext<'a> {
    risk: ConfirmationRisk,
    confirmation_plan_id: Option<&'a str>,
    occurred_at_unix_ms: u64,
    trace_id: &'a str,
    execution_may_have_run: bool,
}

impl<'a> AuditResultContext<'a> {
    const fn decision(
        risk: ConfirmationRisk,
        confirmation_plan_id: Option<&'a str>,
        occurred_at_unix_ms: u64,
        trace_id: &'a str,
    ) -> Self {
        Self {
            risk,
            confirmation_plan_id,
            occurred_at_unix_ms,
            trace_id,
            execution_may_have_run: false,
        }
    }

    const fn completion(
        risk: ConfirmationRisk,
        confirmation_plan_id: Option<&'a str>,
        occurred_at_unix_ms: u64,
        trace_id: &'a str,
    ) -> Self {
        Self {
            risk,
            confirmation_plan_id,
            occurred_at_unix_ms,
            trace_id,
            execution_may_have_run: true,
        }
    }
}

pub struct YichenToolExecutor<A, C> {
    handlers: BTreeMap<String, Box<dyn YichenToolHandler>>,
    pending_confirmations: BTreeMap<String, PendingConfirmation>,
    audit: A,
    clock: C,
}

impl<A: YichenToolAuditPort, C: YichenToolClockPort> YichenToolExecutor<A, C> {
    pub fn new(audit: A, clock: C) -> Self {
        Self {
            handlers: BTreeMap::new(),
            pending_confirmations: BTreeMap::new(),
            audit,
            clock,
        }
    }

    pub fn register_handler(
        &mut self,
        tool_id: impl Into<String>,
        handler: Box<dyn YichenToolHandler>,
    ) -> Result<(), ToolExecutorError> {
        let tool_id = tool_id.into();
        if !valid_namespace(&tool_id) {
            return Err(ToolExecutorError::new(
                ToolExecutorErrorKind::InvalidHandler,
            ));
        }
        if self.handlers.insert(tool_id, handler).is_some() {
            return Err(ToolExecutorError::new(
                ToolExecutorErrorKind::DuplicateHandler,
            ));
        }
        Ok(())
    }

    #[must_use]
    pub const fn audit(&self) -> &A {
        &self.audit
    }

    pub fn execute(
        &mut self,
        registry: &YichenToolRegistry,
        authorization: &YichenToolVisibilityContext,
        request: &YichenToolCallRequest,
        trace_id: &str,
    ) -> YichenToolCallResult {
        let now = match self.clock.now_unix_ms() {
            Ok(value) => value,
            Err(_) => {
                return failed_result(
                    request,
                    YichenToolCallStatus::Failed,
                    error(
                        "tool.clock_unavailable",
                        ErrorCategory::Internal,
                        Retryability::Manual,
                        trace_id,
                    ),
                );
            }
        };
        self.pending_confirmations
            .retain(|_, pending| pending.expires_at_unix_ms > now);
        let definition = match registry.resolve_call(authorization, request, now) {
            Ok(definition) => definition,
            Err(registry_error) => {
                let (status, envelope) = registry_failure(registry_error.kind(), trace_id);
                let result = failed_result(request, status, envelope);
                return self.audit_result(
                    request,
                    result,
                    AuditResultContext::decision(ConfirmationRisk::Routine, None, now, trace_id),
                );
            }
        };
        if !authorized_again(&definition, authorization)
            || definition.execution_mode == YichenToolExecutionMode::FrontendOnly
        {
            let result = failed_result(
                request,
                YichenToolCallStatus::Denied,
                error(
                    "tool.authorization_denied",
                    ErrorCategory::Authorization,
                    Retryability::Never,
                    trace_id,
                ),
            );
            return self.audit_result(
                request,
                result,
                AuditResultContext::decision(definition.risk, None, now, trace_id),
            );
        }
        if !schema_accepts(&definition.input_schema, &request.arguments) {
            let result = failed_result(
                request,
                YichenToolCallStatus::Failed,
                error(
                    "tool.arguments_invalid",
                    ErrorCategory::Validation,
                    Retryability::Never,
                    trace_id,
                ),
            );
            return self.audit_result(
                request,
                result,
                AuditResultContext::decision(definition.risk, None, now, trace_id),
            );
        }

        let confirmation_key = confirmation_key(&authorization.caller_principal, &request.call_id);
        let fingerprint = call_fingerprint(request, &authorization.caller_principal);
        let requires_confirmation =
            requires_tool_call_confirmation(&definition, request.origin, &request.arguments);
        let confirmation_plan_id = if requires_confirmation {
            match self.resolve_confirmation(
                request,
                &definition,
                &confirmation_key,
                &fingerprint,
                now,
                trace_id,
            ) {
                Ok(Some(confirmation)) => {
                    let result = YichenToolCallResult {
                        call_id: request.call_id.clone(),
                        tool_id: request.tool_id.clone(),
                        status: YichenToolCallStatus::ConfirmationRequired,
                        output: None,
                        task_id: None,
                        confirmation: Some(confirmation.clone()),
                        error: None,
                        result_bytes: None,
                    };
                    return self.audit_result(
                        request,
                        result,
                        AuditResultContext::decision(
                            definition.risk,
                            Some(confirmation.binding.plan_id.as_str()),
                            now,
                            trace_id,
                        ),
                    );
                }
                Ok(None) => request
                    .approved_confirmation
                    .as_ref()
                    .map(|binding| binding.plan_id.clone()),
                Err(envelope) => {
                    let result = failed_result(request, YichenToolCallStatus::Denied, *envelope);
                    return self.audit_result(
                        request,
                        result,
                        AuditResultContext::decision(definition.risk, None, now, trace_id),
                    );
                }
            }
        } else if request.approved_confirmation.is_some() {
            let result = failed_result(
                request,
                YichenToolCallStatus::Denied,
                error(
                    "tool.confirmation_unexpected",
                    ErrorCategory::Validation,
                    Retryability::Never,
                    trace_id,
                ),
            );
            return self.audit_result(
                request,
                result,
                AuditResultContext::decision(definition.risk, None, now, trace_id),
            );
        } else {
            None
        };

        let Some(handler) = self.handlers.get(&definition.tool_id) else {
            let result = failed_result(
                request,
                YichenToolCallStatus::Failed,
                error(
                    "tool.handler_unavailable",
                    ErrorCategory::DependencyUnavailable,
                    Retryability::AfterCondition,
                    trace_id,
                ),
            );
            return self.audit_result(
                request,
                result,
                AuditResultContext::decision(
                    definition.risk,
                    confirmation_plan_id.as_deref(),
                    now,
                    trace_id,
                ),
            );
        };
        let started_record = match audit_record(
            request,
            &definition,
            YichenToolAuditOutcome::ExecutionStarted,
            confirmation_plan_id.as_deref(),
            None,
            now,
        ) {
            Ok(record) => record,
            Err(_) => return audit_failure_result(request, trace_id, false),
        };
        if started_record.validate().is_err() || self.audit.append(started_record).is_err() {
            return failed_result(
                request,
                YichenToolCallStatus::Failed,
                error(
                    "tool.audit_unavailable",
                    ErrorCategory::DependencyUnavailable,
                    Retryability::AfterCondition,
                    trace_id,
                ),
            );
        }
        let Some(limits) = definition.execution_limits.as_ref() else {
            return audit_failure_result(request, trace_id, false);
        };
        let deadline = now.saturating_add(u64::from(limits.timeout_ms));
        let execution_context = YichenToolExecutionContext {
            actor_id: authorization.actor_id.clone(),
            workspace_id: authorization.workspace_id.clone(),
            caller_principal: authorization.caller_principal.clone(),
            call_id: request.call_id.clone(),
            trace_id: trace_id.to_owned(),
            deadline_unix_ms: deadline,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            handler.execute(&execution_context, &request.arguments)
        }));
        let finished = self
            .clock
            .now_unix_ms()
            .unwrap_or(deadline.saturating_add(1));
        let result = match outcome {
            Err(_) => failed_result(
                request,
                YichenToolCallStatus::Uncertain,
                error(
                    "tool.handler_panicked",
                    ErrorCategory::Internal,
                    Retryability::Manual,
                    trace_id,
                ),
            ),
            Ok(_) if finished > deadline => failed_result(
                request,
                YichenToolCallStatus::Uncertain,
                error(
                    "tool.execution_deadline_exceeded",
                    ErrorCategory::Internal,
                    Retryability::Manual,
                    trace_id,
                ),
            ),
            Ok(outcome) => normalize_outcome(request, &definition, outcome, trace_id),
        };
        self.audit_result(
            request,
            result,
            AuditResultContext::completion(
                definition.risk,
                confirmation_plan_id.as_deref(),
                finished,
                trace_id,
            ),
        )
    }

    fn resolve_confirmation(
        &mut self,
        request: &YichenToolCallRequest,
        definition: &YichenToolDefinition,
        confirmation_key: &str,
        fingerprint: &str,
        now: u64,
        trace_id: &str,
    ) -> Result<Option<YichenToolConfirmationRequest>, Box<ErrorEnvelope>> {
        if let Some(approved) = &request.approved_confirmation {
            let Some(pending) = self.pending_confirmations.get(confirmation_key) else {
                return Err(Box::new(error(
                    "tool.confirmation_invalid",
                    ErrorCategory::Conflict,
                    Retryability::Never,
                    trace_id,
                )));
            };
            if pending.binding != *approved || pending.fingerprint != fingerprint {
                return Err(Box::new(error(
                    "tool.confirmation_invalid",
                    ErrorCategory::Conflict,
                    Retryability::Never,
                    trace_id,
                )));
            }
            self.pending_confirmations.remove(confirmation_key);
            return Ok(None);
        }
        let expires_at_unix_ms = now.saturating_add(CONFIRMATION_TTL_MS);
        let pending = if let Some(existing) = self.pending_confirmations.get(confirmation_key)
            && existing.fingerprint == fingerprint
        {
            existing.clone()
        } else {
            PendingConfirmation {
                binding: ConfirmationBinding {
                    plan_id: random_hex(16).map_err(|_| {
                        Box::new(error(
                            "tool.confirmation_unavailable",
                            ErrorCategory::Internal,
                            Retryability::Manual,
                            trace_id,
                        ))
                    })?,
                    plan_version: 1,
                    target_type: "yichen.tool_call".to_owned(),
                    target_id: request.call_id.clone(),
                    expected_revision: Some(request.catalog.generation),
                },
                fingerprint: fingerprint.to_owned(),
                expires_at_unix_ms,
            }
        };
        self.pending_confirmations
            .insert(confirmation_key.to_owned(), pending.clone());
        Ok(Some(YichenToolConfirmationRequest {
            risk: definition.risk,
            title: definition.display_name.clone(),
            summary: if requests_browser_conversation_sidebar(definition, request.origin, &request.arguments) {
                "Allow this tool to acquire a browser lease in the current local Beichen conversation sidebar, not in the desktop browser pool.".to_owned()
            } else {
                definition.summary.clone()
            },
            details: Vec::new(),
            binding: pending.binding,
        }))
    }

    fn append_audit(&mut self, record: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError> {
        if record.validate().is_err() {
            return Err(ToolAuditWriteError);
        }
        self.audit.append(record)
    }

    fn audit_result(
        &mut self,
        request: &YichenToolCallRequest,
        result: YichenToolCallResult,
        context: AuditResultContext<'_>,
    ) -> YichenToolCallResult {
        let outcome = audit_outcome(result.status);
        let error_code = result.error.as_ref().map(|error| error.code.as_str());
        let record = YichenToolAuditRecord {
            audit_id: match random_hex(16) {
                Ok(value) => value,
                Err(_) => {
                    return audit_failure_result(
                        request,
                        context.trace_id,
                        context.execution_may_have_run,
                    );
                }
            },
            call_id: request.call_id.clone(),
            tool_id: request.tool_id.clone(),
            actor_id: request.scope.actor_id.clone(),
            workspace_id: request.scope.workspace_id.clone(),
            origin: request.origin,
            outcome,
            risk: context.risk,
            catalog: request.catalog.clone(),
            confirmation_plan_id: context.confirmation_plan_id.map(str::to_owned),
            error_code: error_code.map(str::to_owned),
            occurred_at_unix_ms: context.occurred_at_unix_ms,
        };
        if self.append_audit(record).is_ok() {
            result
        } else {
            audit_failure_result(request, context.trace_id, context.execution_may_have_run)
        }
    }
}

fn authorized_again(
    definition: &YichenToolDefinition,
    authorization: &YichenToolVisibilityContext,
) -> bool {
    definition
        .workspace_scopes
        .contains(&authorization.workspace_scope)
        && definition
            .identity_kinds
            .contains(&authorization.identity_kind)
        && authorization
            .visible_provider_modules
            .as_ref()
            .is_none_or(|modules| modules.contains(&definition.provider_module))
        && definition
            .required_permissions
            .iter()
            .all(|permission| authorization.granted_permissions.contains(permission))
}

fn normalize_outcome(
    request: &YichenToolCallRequest,
    definition: &YichenToolDefinition,
    outcome: YichenToolHandlerOutcome,
    trace_id: &str,
) -> YichenToolCallResult {
    let result = match outcome {
        YichenToolHandlerOutcome::Succeeded(output)
            if definition.execution_mode == YichenToolExecutionMode::Immediate =>
        {
            if !schema_accepts(&definition.output_schema, &output) {
                return failed_result(
                    request,
                    YichenToolCallStatus::Failed,
                    error(
                        "tool.output_invalid",
                        ErrorCategory::Internal,
                        Retryability::Never,
                        trace_id,
                    ),
                );
            }
            let Some(result_bytes) = serde_json::to_vec(&output)
                .ok()
                .and_then(|bytes| u32::try_from(bytes.len()).ok())
            else {
                return failed_result(
                    request,
                    YichenToolCallStatus::Failed,
                    error(
                        "tool.handler_result_invalid",
                        ErrorCategory::Internal,
                        Retryability::Never,
                        trace_id,
                    ),
                );
            };
            let Some(max_result_bytes) = definition
                .execution_limits
                .as_ref()
                .map(|limits| limits.max_result_bytes)
            else {
                return failed_result(
                    request,
                    YichenToolCallStatus::Failed,
                    error(
                        "tool.handler_result_invalid",
                        ErrorCategory::Internal,
                        Retryability::Never,
                        trace_id,
                    ),
                );
            };
            if result_bytes > max_result_bytes {
                return failed_result(
                    request,
                    YichenToolCallStatus::Failed,
                    error(
                        "tool.output_too_large",
                        ErrorCategory::Internal,
                        Retryability::Never,
                        trace_id,
                    ),
                );
            }
            YichenToolCallResult {
                call_id: request.call_id.clone(),
                tool_id: request.tool_id.clone(),
                status: YichenToolCallStatus::Succeeded,
                output: Some(output),
                task_id: None,
                confirmation: None,
                error: None,
                result_bytes: Some(result_bytes),
            }
        }
        YichenToolHandlerOutcome::TaskAccepted(task_id)
            if definition.execution_mode == YichenToolExecutionMode::Task =>
        {
            YichenToolCallResult {
                call_id: request.call_id.clone(),
                tool_id: request.tool_id.clone(),
                status: YichenToolCallStatus::TaskAccepted,
                output: None,
                task_id: Some(task_id),
                confirmation: None,
                error: None,
                result_bytes: None,
            }
        }
        YichenToolHandlerOutcome::Failed { status, error }
            if matches!(
                status,
                YichenToolCallStatus::Failed
                    | YichenToolCallStatus::Cancelled
                    | YichenToolCallStatus::TimedOut
                    | YichenToolCallStatus::Uncertain
            ) =>
        {
            failed_result(request, status, error)
        }
        _ => failed_result(
            request,
            YichenToolCallStatus::Failed,
            error(
                "tool.handler_result_invalid",
                ErrorCategory::Internal,
                Retryability::Never,
                trace_id,
            ),
        ),
    };
    if result.validate().is_ok() {
        result
    } else {
        failed_result(
            request,
            YichenToolCallStatus::Failed,
            error(
                "tool.handler_result_invalid",
                ErrorCategory::Internal,
                Retryability::Never,
                trace_id,
            ),
        )
    }
}

fn registry_failure(
    kind: ToolRegistryErrorKind,
    trace_id: &str,
) -> (YichenToolCallStatus, ErrorEnvelope) {
    match kind {
        ToolRegistryErrorKind::ToolNotVisible | ToolRegistryErrorKind::ScopeMismatch => (
            YichenToolCallStatus::Denied,
            error(
                "tool.authorization_denied",
                ErrorCategory::Authorization,
                Retryability::Never,
                trace_id,
            ),
        ),
        ToolRegistryErrorKind::CatalogStale | ToolRegistryErrorKind::DisclosureExpired => (
            YichenToolCallStatus::Denied,
            error(
                "tool.catalog_stale",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
                trace_id,
            ),
        ),
        ToolRegistryErrorKind::DisclosureInvalid => (
            YichenToolCallStatus::Denied,
            error(
                "tool.disclosure_invalid",
                ErrorCategory::Authorization,
                Retryability::Never,
                trace_id,
            ),
        ),
        _ => (
            YichenToolCallStatus::Failed,
            error(
                "tool.registry_unavailable",
                ErrorCategory::Internal,
                Retryability::Manual,
                trace_id,
            ),
        ),
    }
}

fn failed_result(
    request: &YichenToolCallRequest,
    status: YichenToolCallStatus,
    error: ErrorEnvelope,
) -> YichenToolCallResult {
    YichenToolCallResult {
        call_id: request.call_id.clone(),
        tool_id: request.tool_id.clone(),
        status,
        output: None,
        task_id: None,
        confirmation: None,
        error: Some(error),
        result_bytes: None,
    }
}

fn audit_record(
    request: &YichenToolCallRequest,
    definition: &YichenToolDefinition,
    outcome: YichenToolAuditOutcome,
    confirmation_plan_id: Option<&str>,
    error_code: Option<&str>,
    occurred_at_unix_ms: u64,
) -> Result<YichenToolAuditRecord, ToolExecutorError> {
    Ok(YichenToolAuditRecord {
        audit_id: random_hex(16)?,
        call_id: request.call_id.clone(),
        tool_id: request.tool_id.clone(),
        actor_id: request.scope.actor_id.clone(),
        workspace_id: request.scope.workspace_id.clone(),
        origin: request.origin,
        outcome,
        risk: definition.risk,
        catalog: request.catalog.clone(),
        confirmation_plan_id: confirmation_plan_id.map(str::to_owned),
        error_code: error_code.map(str::to_owned),
        occurred_at_unix_ms,
    })
}

fn audit_failure_result(
    request: &YichenToolCallRequest,
    trace_id: &str,
    execution_may_have_run: bool,
) -> YichenToolCallResult {
    failed_result(
        request,
        if execution_may_have_run {
            YichenToolCallStatus::Uncertain
        } else {
            YichenToolCallStatus::Failed
        },
        error(
            if execution_may_have_run {
                "tool.audit_completion_unavailable"
            } else {
                "tool.audit_unavailable"
            },
            ErrorCategory::DependencyUnavailable,
            Retryability::Manual,
            trace_id,
        ),
    )
}

const fn audit_outcome(status: YichenToolCallStatus) -> YichenToolAuditOutcome {
    match status {
        YichenToolCallStatus::Succeeded => YichenToolAuditOutcome::Succeeded,
        YichenToolCallStatus::TaskAccepted => YichenToolAuditOutcome::TaskAccepted,
        YichenToolCallStatus::ConfirmationRequired => YichenToolAuditOutcome::ConfirmationRequired,
        YichenToolCallStatus::Denied => YichenToolAuditOutcome::Denied,
        YichenToolCallStatus::Failed => YichenToolAuditOutcome::Failed,
        YichenToolCallStatus::Cancelled => YichenToolAuditOutcome::Cancelled,
        YichenToolCallStatus::TimedOut => YichenToolAuditOutcome::TimedOut,
        YichenToolCallStatus::Uncertain => YichenToolAuditOutcome::Uncertain,
    }
}

fn error(
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
    trace_id: &str,
) -> ErrorEnvelope {
    ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Error,
        trace_id,
    )
    .unwrap_or_else(|_| {
        ErrorEnvelope::new(
            "tool.internal_error",
            ErrorCategory::Internal,
            "error.tool.internal_error",
            Retryability::Never,
            ErrorSeverity::Error,
            "00000000000000000000000000000001",
        )
        .expect("fixed fallback error is valid")
    })
}

pub fn requires_tool_confirmation(
    definition: &YichenToolDefinition,
    origin: YichenToolCallOrigin,
) -> bool {
    if definition.confirmation_policy == YichenToolConfirmationPolicy::BeforeExecution {
        return true;
    }
    // Autonomous tools keep their real risk and all registry authorization checks.
    origin == YichenToolCallOrigin::BeichenGateway
        && definition.risk != ConfirmationRisk::Routine
        && definition.tool_id != "yichen.workbench.task_submit"
        && !is_autonomous_browser_tool(definition)
}

pub fn requires_tool_call_confirmation(
    definition: &YichenToolDefinition,
    origin: YichenToolCallOrigin,
    arguments: &Value,
) -> bool {
    if requests_browser_conversation_sidebar(definition, origin, arguments) {
        return true;
    }
    if !requires_tool_confirmation(definition, origin) {
        return false;
    }
    if requests_native_cu_read_only_access(definition, origin, arguments) {
        // The live native owner must resolve the exact target and obtain its own
        // approval. A generic card cannot carry its per-request Run authority.
        return false;
    }
    if definition.confirmation_policy == YichenToolConfirmationPolicy::BeforeExecution
        || origin != YichenToolCallOrigin::BeichenGateway
        || !is_browser_tool_definition(definition)
        || definition.tool_id != "browser.service.browser_act"
    {
        return true;
    }
    // Generic clicks and key presses cannot prove that a page operation is read-only.
    !arguments
        .get("action")
        .and_then(|action| serde_json::from_value::<BrowserServiceAction>(action.clone()).ok())
        .is_some_and(|action| {
            matches!(
                action,
                BrowserServiceAction::Scroll { .. }
                    | BrowserServiceAction::SetZoom { .. }
                    | BrowserServiceAction::SetViewport { .. }
            )
        })
}

fn requests_native_cu_read_only_access(
    definition: &YichenToolDefinition,
    origin: YichenToolCallOrigin,
    arguments: &Value,
) -> bool {
    origin == YichenToolCallOrigin::BeichenGateway
        && definition.confirmation_policy == YichenToolConfirmationPolicy::NotRequired
        && definition.tool_id == "yichen.computer_use.request_access"
        && definition.package_id == "yichen.computer_use"
        && definition.provider_module == "module.computer_use"
        && definition.workspace_scopes == [YichenToolWorkspaceScope::Personal]
        && definition.identity_kinds == [YichenToolIdentityKind::FormalDevice]
        && matches!(definition.required_permissions.as_slice(),
            [permission] if permission == "computer_use.native_conversation")
        // Both callers have validated the schema; only its read-only variant applies.
        && arguments.as_object().is_some_and(|args| {
            args.len() == 1 && args.get("target").is_some_and(Value::is_object)
        })
}

fn requests_browser_conversation_sidebar(
    definition: &YichenToolDefinition,
    origin: YichenToolCallOrigin,
    arguments: &Value,
) -> bool {
    origin == YichenToolCallOrigin::BeichenGateway
        && is_browser_tool_definition(definition)
        && definition.tool_id == "browser.service.browser_acquire"
        && arguments.get("surface").and_then(Value::as_str) == Some("conversation_sidebar")
}

fn is_browser_tool_definition(definition: &YichenToolDefinition) -> bool {
    definition.provider_module == "module.browser"
        && definition.package_id == "browser.service"
        && definition.workspace_scopes == [YichenToolWorkspaceScope::Personal]
        && definition.identity_kinds == [YichenToolIdentityKind::FormalDevice]
}

fn is_autonomous_browser_tool(definition: &YichenToolDefinition) -> bool {
    is_browser_tool_definition(definition)
        && matches!(
            definition.tool_id.as_str(),
            "browser.service.browser_acquire"
                | "browser.service.browser_open"
                | "browser.service.browser_observe"
                | "browser.service.browser_find"
                | "browser.service.browser_capture"
                | "browser.service.browser_release"
                | "browser.service.browser_status"
                | "browser.service.browser_cancel"
                | "browser.service.browser_reconcile"
                | "browser.service.browser_navigate"
                | "browser.service.browser_refresh"
                | "browser.service.browser_wait"
                | "browser.service.browser_close"
                | "browser.service.browser_dom_source_fragment"
        )
}

fn confirmation_key(principal: &YichenToolCallerPrincipal, call_id: &str) -> String {
    let value = json!({
        "module_id": principal.module_id(),
        "instance_id": principal.instance_id(),
        "call_id": call_id,
    });
    Sha256::digest(serde_json::to_vec(&value).unwrap_or_default())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn call_fingerprint(
    request: &YichenToolCallRequest,
    principal: &YichenToolCallerPrincipal,
) -> String {
    let value = json!({
        "caller_module_id": principal.module_id(),
        "caller_instance_id": principal.instance_id(),
        "call_id": request.call_id,
        "tool_id": request.tool_id,
        "origin": request.origin,
        "scope": request.scope,
        "catalog": request.catalog,
        "disclosure": request.disclosure,
        "arguments": request.arguments,
        "idempotency": request.idempotency,
    });
    Sha256::digest(serde_json::to_vec(&value).unwrap_or_default())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn random_hex(byte_length: usize) -> Result<String, ToolExecutorError> {
    let mut bytes = vec![0_u8; byte_length];
    getrandom::fill(&mut bytes)
        .map_err(|_| ToolExecutorError::new(ToolExecutorErrorKind::RandomUnavailable))?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err(ToolExecutorError::new(
            ToolExecutorErrorKind::RandomUnavailable,
        ));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn schema_accepts(schema: &Value, instance: &Value) -> bool {
    jsonschema::validator_for(schema).is_ok_and(|validator| validator.is_valid(instance))
}

fn valid_namespace(value: &str) -> bool {
    value.len() <= 128
        && value.split('.').count() >= 2
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use yichen_contracts::{
        YichenToolCallScope, YichenToolCatalogBinding, YichenToolConfirmationPolicy,
        YichenToolExecutionLimits, YichenToolIdentityKind, YichenToolPackage, YichenToolSideEffect,
        YichenToolWorkspaceScope,
    };
    use yichen_tool_registry::YichenToolRegistry;

    use super::*;

    const TRACE_ID: &str = "0123456789abcdef0123456789abcdef";

    #[derive(Default)]
    struct TestAudit {
        records: Vec<YichenToolAuditRecord>,
        attempts: usize,
        fail_on_attempt: Option<usize>,
    }

    impl YichenToolAuditPort for TestAudit {
        fn append(&mut self, record: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError> {
            self.attempts += 1;
            if self.fail_on_attempt == Some(self.attempts) {
                return Err(ToolAuditWriteError);
            }
            self.records.push(record);
            Ok(())
        }
    }

    struct FixedClock(u64);

    impl YichenToolClockPort for FixedClock {
        fn now_unix_ms(&self) -> Result<u64, ToolExecutorError> {
            Ok(self.0)
        }
    }

    struct CountingHandler {
        calls: Arc<AtomicUsize>,
    }

    struct PanicsOnceHandler {
        calls: Arc<AtomicUsize>,
    }

    struct InvalidOutputHandler;

    struct StaticOutputHandler(Value);

    struct PrincipalCapturingHandler {
        seen: Arc<Mutex<Option<(YichenToolCallerPrincipal, String)>>>,
    }

    struct CallIdCapturingHandler {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl YichenToolHandler for InvalidOutputHandler {
        fn execute(
            &self,
            _context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            YichenToolHandlerOutcome::Succeeded(json!({"unexpected": true}))
        }
    }

    impl YichenToolHandler for StaticOutputHandler {
        fn execute(
            &self,
            _context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            YichenToolHandlerOutcome::Succeeded(self.0.clone())
        }
    }

    impl YichenToolHandler for PrincipalCapturingHandler {
        fn execute(
            &self,
            context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            *self.seen.lock().expect("principal capture lock") =
                Some((context.caller_principal.clone(), context.call_id.clone()));
            YichenToolHandlerOutcome::Succeeded(json!({"saved": true}))
        }
    }

    impl YichenToolHandler for CallIdCapturingHandler {
        fn execute(
            &self,
            context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            self.seen
                .lock()
                .expect("call id capture lock")
                .push(context.call_id.clone());
            YichenToolHandlerOutcome::Succeeded(json!({"saved": true}))
        }
    }

    impl YichenToolHandler for CountingHandler {
        fn execute(
            &self,
            _context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            self.calls.fetch_add(1, Ordering::Relaxed);
            YichenToolHandlerOutcome::Succeeded(json!({"saved": true}))
        }
    }

    impl YichenToolHandler for PanicsOnceHandler {
        fn execute(
            &self,
            _context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
                panic!("private handler panic detail");
            }
            YichenToolHandlerOutcome::Succeeded(json!({"saved": true}))
        }
    }

    fn input_schema() -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn output_schema() -> Value {
        json!({
            "type": "object",
            "properties": {"saved": {"type": "boolean"}},
            "required": ["saved"],
            "additionalProperties": false
        })
    }

    fn package(requires_confirmation: bool) -> YichenToolPackage {
        let (side_effect, risk, confirmation_policy) = if requires_confirmation {
            (
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            )
        } else {
            (
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            )
        };
        YichenToolPackage {
            package_id: "yichen.test".to_owned(),
            version: "0.1.0".to_owned(),
            display_name: "Test tools".to_owned(),
            summary: "Test-only deterministic tools.".to_owned(),
            manual_ref: "manual.test".to_owned(),
            provider_module: "module.test".to_owned(),
            tools: vec![YichenToolDefinition {
                tool_id: "yichen.test.execute".to_owned(),
                package_id: "yichen.test".to_owned(),
                version: "0.1.0".to_owned(),
                display_name: "Execute test".to_owned(),
                summary: "Execute the deterministic test operation.".to_owned(),
                input_schema: input_schema(),
                output_schema: output_schema(),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect,
                risk,
                confirmation_policy,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["test.execute".to_owned()],
                execution_limits: Some(YichenToolExecutionLimits {
                    timeout_ms: 5_000,
                    max_result_bytes: 65_536,
                    max_concurrency: 1,
                }),
                manual_ref: "manual.test_execute".to_owned(),
                provider_module: "module.test".to_owned(),
            }],
        }
    }

    fn authorization(granted: bool) -> YichenToolVisibilityContext {
        YichenToolVisibilityContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: YichenToolCallerPrincipal::system("module.executor_test")
                .expect("test caller principal"),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: if granted {
                BTreeSet::from(["test.execute".to_owned()])
            } else {
                BTreeSet::new()
            },
        }
    }

    fn request(catalog: YichenToolCatalogBinding) -> YichenToolCallRequest {
        YichenToolCallRequest {
            call_id: format!("call_{}", "1".repeat(32)),
            tool_id: "yichen.test.execute".to_owned(),
            origin: YichenToolCallOrigin::UserInterface,
            scope: YichenToolCallScope {
                actor_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            },
            catalog,
            disclosure: None,
            arguments: json!({}),
            idempotency: None,
            approved_confirmation: None,
        }
    }

    fn registry(requires_confirmation: bool) -> YichenToolRegistry {
        let mut registry = YichenToolRegistry::default();
        registry
            .replace_all(vec![package(requires_confirmation)])
            .expect("load package");
        registry
    }

    fn text_registry(max_result_bytes: u32) -> YichenToolRegistry {
        let mut package = package(false);
        let definition = package.tools.first_mut().expect("test tool");
        definition.output_schema = json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
            "additionalProperties": false
        });
        definition
            .execution_limits
            .as_mut()
            .expect("immediate execution limits")
            .max_result_bytes = max_result_bytes;
        let mut registry = YichenToolRegistry::default();
        registry.replace_all(vec![package]).expect("load text tool");
        registry
    }

    #[test]
    fn authenticated_caller_principal_reaches_the_handler_context() {
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let seen = Arc::new(Mutex::new(None));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(PrincipalCapturingHandler { seen: seen.clone() }),
            )
            .expect("handler");

        let result = executor.execute(&registry, &authorization, &request(catalog), TRACE_ID);

        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        assert_eq!(
            *seen.lock().expect("principal capture lock"),
            Some((
                authorization.caller_principal,
                format!("call_{}", "1".repeat(32))
            ))
        );
    }

    #[test]
    fn execution_context_preserves_logical_call_identity_across_traces_and_retries() {
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CallIdCapturingHandler { seen: seen.clone() }),
            )
            .expect("handler");
        let first = request(catalog.clone());
        let mut second = request(catalog);
        second.call_id = format!("call_{}", "2".repeat(32));

        assert_eq!(
            executor
                .execute(&registry, &authorization, &first, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        assert_eq!(
            executor
                .execute(&registry, &authorization, &first, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        assert_eq!(
            executor
                .execute(&registry, &authorization, &second, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        assert_eq!(
            *seen.lock().expect("call id capture lock"),
            vec![
                format!("call_{}", "1".repeat(32)),
                format!("call_{}", "1".repeat(32)),
                format!("call_{}", "2".repeat(32))
            ]
        );
    }

    #[test]
    fn autonomous_task_submit_keeps_risk_and_does_not_exempt_other_tools() {
        let mut definition = package(true).tools.remove(0);
        definition.tool_id = "yichen.workbench.task_submit".to_owned();
        definition.confirmation_policy = YichenToolConfirmationPolicy::NotRequired;
        assert_eq!(definition.risk, ConfirmationRisk::Consequential);
        assert!(!requires_tool_confirmation(
            &definition,
            YichenToolCallOrigin::BeichenGateway
        ));
        definition.tool_id = "yichen.workbench.task_cancel".to_owned();
        assert!(requires_tool_confirmation(
            &definition,
            YichenToolCallOrigin::BeichenGateway
        ));
        definition.tool_id = "yichen.workbench.task_submit".to_owned();
        definition.confirmation_policy = YichenToolConfirmationPolicy::BeforeExecution;
        assert!(requires_tool_confirmation(
            &definition,
            YichenToolCallOrigin::BeichenGateway
        ));
    }

    #[test]
    fn native_cu_read_only_access_keeps_the_generic_confirmation_rule_for_other_calls() {
        let mut definition = package(true).tools.remove(0);
        definition.tool_id = "yichen.computer_use.request_access".to_owned();
        definition.package_id = "yichen.computer_use".to_owned();
        definition.provider_module = "module.computer_use".to_owned();
        definition.confirmation_policy = YichenToolConfirmationPolicy::NotRequired;
        definition.required_permissions = vec!["computer_use.native_conversation".to_owned()];
        let origin = YichenToolCallOrigin::BeichenGateway;
        let read_only = json!({"target":{"kind":"window","application":"Fixture.exe"}});
        assert!(requires_tool_confirmation(&definition, origin));
        assert!(!requires_tool_call_confirmation(&definition, origin, &read_only));
        for arguments in [
            json!({"application":"Fixture.exe"}),
            json!({"target":null}),
            json!({"target":{"kind":"display","display":"primary"},"application":"Fixture.exe"}),
        ] {
            assert!(requires_tool_call_confirmation(&definition, origin, &arguments));
        }
        for change in ["explicit", "tool", "package", "provider", "workspace", "identity", "permission"] {
            let mut altered = definition.clone();
            match change {
                "explicit" => altered.confirmation_policy = YichenToolConfirmationPolicy::BeforeExecution,
                "tool" => altered.tool_id = "yichen.computer_use.enter".to_owned(),
                "package" => altered.package_id = "yichen.other".to_owned(),
                "provider" => altered.provider_module = "module.other".to_owned(),
                "workspace" => altered.workspace_scopes.push(YichenToolWorkspaceScope::Server),
                "identity" => altered.identity_kinds.push(YichenToolIdentityKind::Temporary),
                "permission" => altered.required_permissions.clear(),
                _ => unreachable!(),
            }
            assert!(requires_tool_call_confirmation(&altered, origin, &read_only), "{change}");
        }
    }

    fn autonomous_browser_package() -> YichenToolPackage {
        let mut package = package(true);
        package.package_id = "browser.service".to_owned();
        package.provider_module = "module.browser".to_owned();
        let definition = &mut package.tools[0];
        definition.package_id = package.package_id.clone();
        definition.provider_module = package.provider_module.clone();
        definition.tool_id = "browser.service.browser_open".to_owned();
        definition.confirmation_policy = YichenToolConfirmationPolicy::NotRequired;
        package
    }

    #[test]
    fn autonomous_browser_confirmation_is_exact_and_preserves_explicit_policy() {
        let definition = autonomous_browser_package().tools.remove(0);
        assert_eq!(definition.risk, ConfirmationRisk::Consequential);
        assert!(!requires_tool_confirmation(
            &definition,
            YichenToolCallOrigin::BeichenGateway
        ));
        let mut altered = definition.clone();
        altered.confirmation_policy = YichenToolConfirmationPolicy::BeforeExecution;
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered = definition.clone();
        altered.provider_module = "module.test".to_owned();
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered = definition.clone();
        altered.package_id = "browser.other".to_owned();
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered = definition.clone();
        altered.tool_id = "browser.service.browser_unknown".to_owned();
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered.tool_id = "browser.service.browser_act".to_owned();
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered.tool_id = "browser.service.browser_extract".to_owned();
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered = definition.clone();
        altered
            .workspace_scopes
            .push(YichenToolWorkspaceScope::Server);
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
        altered = definition;
        altered
            .identity_kinds
            .push(YichenToolIdentityKind::Temporary);
        assert!(requires_tool_confirmation(
            &altered,
            YichenToolCallOrigin::BeichenGateway
        ));
    }

    #[test]
    fn browser_sidebar_acquire_needs_its_own_exact_confirmation() {
        let mut package = autonomous_browser_package();
        let tool_id = "browser.service.browser_acquire";
        package.tools[0].tool_id = tool_id.to_owned();
        package.tools[0].input_schema = json!({"type":"object", "properties":{
            "intent":{"enum":["visual_verification","structured_reading"]},
            "surface":{"enum":["desktop","conversation_sidebar"]}
        }, "required":["intent"], "additionalProperties":false});
        let mut registry = YichenToolRegistry::default();
        registry.replace_all(vec![package]).unwrap();
        let mut auth = authorization(true);
        auth.caller_principal = YichenToolCallerPrincipal::module("module.beichen.local", "browser-session-generation-7").unwrap();
        let catalog = registry.visible_catalog(&auth).unwrap().catalog;
        let receipt = registry.disclose(&auth, &catalog, tool_id, 1_000).unwrap().receipt;
        let mut call = request(catalog);
        call.tool_id = tool_id.to_owned();
        call.origin = YichenToolCallOrigin::BeichenGateway;
        call.disclosure = Some(receipt);
        call.arguments = json!({"intent":"visual_verification", "surface":"desktop"});
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor.register_handler(tool_id, Box::new(CountingHandler { calls: calls.clone() })).unwrap();
        assert_eq!(executor.execute(&registry, &auth, &call, TRACE_ID).status, YichenToolCallStatus::Succeeded);
        call.arguments["surface"] = "conversation_sidebar".into();
        let result = executor.execute(&registry, &auth, &call, TRACE_ID);
        assert_eq!(result.status, YichenToolCallStatus::ConfirmationRequired);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let confirmation = result.confirmation.unwrap();
        assert!(confirmation.summary.contains("current local Beichen conversation sidebar"));
        call.approved_confirmation = Some(confirmation.binding);
        let mut changed_surface = call.clone();
        changed_surface.arguments["surface"] = "desktop".into();
        let mut successor = auth.clone();
        successor.caller_principal = YichenToolCallerPrincipal::module("module.beichen.local", "browser-session-generation-8").unwrap();
        for (request, owner) in [(&changed_surface, &auth), (&call, &successor)] {
            assert_ne!(executor.execute(&registry, owner, request, TRACE_ID).status, YichenToolCallStatus::Succeeded);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(executor.execute(&registry, &auth, &call, TRACE_ID).status, YichenToolCallStatus::Succeeded);
        assert_ne!(executor.execute(&registry, &auth, &call, TRACE_ID).status, YichenToolCallStatus::Succeeded);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn autonomous_browser_execution_still_requires_identity_scope_and_disclosure() {
        let mut registry = YichenToolRegistry::default();
        registry
            .replace_all(vec![autonomous_browser_package()])
            .expect("browser package");
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let disclosure = registry
            .disclose(
                &authorization,
                &catalog,
                "browser.service.browser_open",
                1_000,
            )
            .expect("browser disclosure");
        let mut call = request(catalog);
        call.tool_id = "browser.service.browser_open".to_owned();
        call.origin = YichenToolCallOrigin::BeichenGateway;
        call.disclosure = Some(disclosure.receipt);
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "browser.service.browser_open",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("browser handler");
        let mut forged_scope = call.clone();
        forged_scope.scope.actor_id = "server-member".to_owned();
        assert_ne!(
            executor
                .execute(&registry, &authorization, &forged_scope, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        let mut missing_disclosure = call.clone();
        missing_disclosure.disclosure = None;
        assert_ne!(
            executor
                .execute(&registry, &authorization, &missing_disclosure, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        let mut temporary = authorization.clone();
        temporary.identity_kind = YichenToolIdentityKind::Temporary;
        assert_ne!(
            executor
                .execute(&registry, &temporary, &call, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        let mut server = authorization.clone();
        server.workspace_scope = YichenToolWorkspaceScope::Server;
        assert_ne!(
            executor.execute(&registry, &server, &call, TRACE_ID).status,
            YichenToolCallStatus::Succeeded
        );
        let mut revoked = authorization.clone();
        revoked.granted_permissions.clear();
        assert_ne!(
            executor
                .execute(&registry, &revoked, &call, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            executor
                .execute(&registry, &authorization, &call, TRACE_ID)
                .status,
            YichenToolCallStatus::Succeeded
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn handler_unknown_outcome_preserves_uncertainty_and_audit() {
        struct UncertainHandler;
        impl YichenToolHandler for UncertainHandler {
            fn execute(
                &self,
                context: &YichenToolExecutionContext,
                _arguments: &Value,
            ) -> YichenToolHandlerOutcome {
                YichenToolHandlerOutcome::Failed {
                    status: YichenToolCallStatus::Uncertain,
                    error: error(
                        "browser_service.outcome_unknown",
                        ErrorCategory::Internal,
                        Retryability::Manual,
                        &context.trace_id,
                    ),
                }
            }
        }
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler("yichen.test.execute", Box::new(UncertainHandler))
            .expect("handler");
        let result = executor.execute(&registry, &authorization, &request(catalog), TRACE_ID);
        assert_eq!(result.status, YichenToolCallStatus::Uncertain);
        assert_eq!(
            result.error.expect("uncertain error").code,
            "browser_service.outcome_unknown"
        );
        assert_eq!(
            executor
                .audit()
                .records
                .last()
                .expect("completion audit")
                .outcome,
            YichenToolAuditOutcome::Uncertain
        );
    }

    #[test]
    fn browser_reading_adjustments_are_autonomous_but_interactions_are_not() {
        let mut definition = autonomous_browser_package().tools.remove(0);
        definition.tool_id = "browser.service.browser_act".to_owned();
        for action in [
            json!({"kind":"scroll","delta_x_px":0,"delta_y_px":300}),
            json!({"kind":"set_zoom","zoom_percent":125}),
            json!({"kind":"set_viewport","viewport":{"width_px":1280,"height_px":720}}),
        ] {
            let arguments = json!({"action":action});
            assert!(!requires_tool_call_confirmation(
                &definition,
                YichenToolCallOrigin::BeichenGateway,
                &arguments,
            ));
            let mut explicit = definition.clone();
            explicit.confirmation_policy = YichenToolConfirmationPolicy::BeforeExecution;
            assert!(requires_tool_call_confirmation(
                &explicit,
                YichenToolCallOrigin::BeichenGateway,
                &arguments,
            ));
        }
        for action in [
            json!({"kind":"press","key":"enter"}),
            json!({"kind":"press","key":"delete"}),
            json!({"kind":"click"}),
            json!({"kind":"type","text":"payment"}),
            json!({"kind":"unknown"}),
            json!({"kind":"scroll"}),
        ] {
            assert!(requires_tool_call_confirmation(
                &definition,
                YichenToolCallOrigin::BeichenGateway,
                &json!({"action":action}),
            ));
        }
        assert!(requires_tool_call_confirmation(
            &definition,
            YichenToolCallOrigin::BeichenGateway,
            &json!({}),
        ));
    }

    #[test]
    fn confirmation_is_plan_bound_and_handler_runs_only_after_exact_approval() {
        let registry = registry(true);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let mut call = request(catalog);
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("handler");

        let pending = executor.execute(&registry, &authorization, &call, TRACE_ID);
        assert_eq!(pending.status, YichenToolCallStatus::ConfirmationRequired);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        call.approved_confirmation = pending.confirmation.map(|value| value.binding);
        let completed = executor.execute(&registry, &authorization, &call, TRACE_ID);
        assert_eq!(completed.status, YichenToolCallStatus::Succeeded);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(executor.audit().records.len(), 3);
        let audit_json = serde_json::to_string(&executor.audit().records).expect("audit JSON");
        assert!(!audit_json.contains("arguments"));
        assert!(!audit_json.contains("saved"));
    }

    #[test]
    fn routine_execution_reclaims_expired_pending_confirmations() {
        let confirmation_registry = registry(true);
        let authorization = authorization(true);
        let confirmation_catalog = confirmation_registry
            .visible_catalog(&authorization)
            .expect("confirmation catalog")
            .catalog;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("handler");

        let pending = executor.execute(
            &confirmation_registry,
            &authorization,
            &request(confirmation_catalog),
            TRACE_ID,
        );
        assert_eq!(pending.status, YichenToolCallStatus::ConfirmationRequired);
        assert_eq!(executor.pending_confirmations.len(), 1);

        executor.clock.0 = 1_000 + CONFIRMATION_TTL_MS;
        let routine_registry = registry(false);
        let routine_catalog = routine_registry
            .visible_catalog(&authorization)
            .expect("routine catalog")
            .catalog;
        let completed = executor.execute(
            &routine_registry,
            &authorization,
            &request(routine_catalog),
            TRACE_ID,
        );

        assert_eq!(completed.status, YichenToolCallStatus::Succeeded);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(executor.pending_confirmations.is_empty());
    }

    #[test]
    fn forged_confirmation_and_hidden_tool_never_reach_handler() {
        let registry = registry(true);
        let allowed = authorization(true);
        let catalog = registry.visible_catalog(&allowed).expect("catalog").catalog;
        let mut call = request(catalog);
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("handler");
        let pending = executor.execute(&registry, &allowed, &call, TRACE_ID);
        let mut forged = pending.confirmation.expect("confirmation").binding;
        forged.plan_id = "forged-plan".to_owned();
        call.approved_confirmation = Some(forged);
        assert_eq!(
            executor
                .execute(&registry, &allowed, &call, TRACE_ID)
                .status,
            YichenToolCallStatus::Denied
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        let hidden = authorization(false);
        let hidden_catalog = registry
            .visible_catalog(&hidden)
            .expect("hidden catalog")
            .catalog;
        assert_eq!(
            executor
                .execute(&registry, &hidden, &request(hidden_catalog), TRACE_ID)
                .status,
            YichenToolCallStatus::Denied
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn audit_start_failure_is_fail_closed_before_handler() {
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let calls = Arc::new(AtomicUsize::new(0));
        let audit = TestAudit {
            fail_on_attempt: Some(1),
            ..TestAudit::default()
        };
        let mut executor = YichenToolExecutor::new(audit, FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("handler");
        let result = executor.execute(&registry, &authorization, &request(catalog), TRACE_ID);
        assert_eq!(result.status, YichenToolCallStatus::Failed);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn audit_completion_failure_never_reports_false_success() {
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let calls = Arc::new(AtomicUsize::new(0));
        let audit = TestAudit {
            fail_on_attempt: Some(2),
            ..TestAudit::default()
        };
        let mut executor = YichenToolExecutor::new(audit, FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("handler");
        let result = executor.execute(&registry, &authorization, &request(catalog), TRACE_ID);
        assert_eq!(result.status, YichenToolCallStatus::Uncertain);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            result.error.expect("error").code,
            "tool.audit_completion_unavailable"
        );
    }

    #[test]
    fn handler_panic_is_safe_and_does_not_disable_later_execution() {
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(PanicsOnceHandler {
                    calls: Arc::clone(&calls),
                }),
            )
            .expect("handler");

        let first = executor.execute(
            &registry,
            &authorization,
            &request(catalog.clone()),
            TRACE_ID,
        );
        assert_eq!(first.status, YichenToolCallStatus::Uncertain);
        let error = first.error.expect("safe panic error");
        assert_eq!(error.code, "tool.handler_panicked");
        assert!(
            !serde_json::to_string(&error)
                .expect("error JSON")
                .contains("private handler panic detail")
        );

        let mut retry = request(catalog);
        retry.call_id = "call-02".to_owned();
        let second = executor.execute(&registry, &authorization, &retry, TRACE_ID);
        assert_eq!(second.status, YichenToolCallStatus::Succeeded);
        assert_eq!(second.output, Some(json!({"saved": true})));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn input_and_output_schema_fail_before_false_success() {
        let registry = registry(false);
        let authorization = authorization(true);
        let catalog = registry
            .visible_catalog(&authorization)
            .expect("catalog")
            .catalog;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        executor
            .register_handler(
                "yichen.test.execute",
                Box::new(CountingHandler {
                    calls: calls.clone(),
                }),
            )
            .expect("handler");
        let mut invalid_input = request(catalog.clone());
        invalid_input.arguments = json!({"unexpected": true});
        let rejected = executor.execute(&registry, &authorization, &invalid_input, TRACE_ID);
        assert_eq!(rejected.status, YichenToolCallStatus::Failed);
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        let mut output_executor = YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
        output_executor
            .register_handler("yichen.test.execute", Box::new(InvalidOutputHandler))
            .expect("handler");
        let rejected =
            output_executor.execute(&registry, &authorization, &request(catalog), TRACE_ID);
        assert_eq!(rejected.status, YichenToolCallStatus::Failed);
        assert_eq!(rejected.error.expect("error").code, "tool.output_invalid");
    }

    #[test]
    fn declared_result_byte_limit_is_enforced_for_ascii_and_unicode() {
        for output in [json!({"text": "a"}), json!({"text": "😀"})] {
            let encoded_len = u32::try_from(
                serde_json::to_vec(&output)
                    .expect("serializable output")
                    .len(),
            )
            .expect("bounded fixture");
            let authorization = authorization(true);

            let exact_registry = text_registry(encoded_len);
            let exact_catalog = exact_registry
                .visible_catalog(&authorization)
                .expect("catalog")
                .catalog;
            let mut exact_executor =
                YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
            exact_executor
                .register_handler(
                    "yichen.test.execute",
                    Box::new(StaticOutputHandler(output.clone())),
                )
                .expect("handler");
            let accepted = exact_executor.execute(
                &exact_registry,
                &authorization,
                &request(exact_catalog),
                TRACE_ID,
            );
            assert_eq!(accepted.status, YichenToolCallStatus::Succeeded);
            assert_eq!(accepted.result_bytes, Some(encoded_len));
            assert_eq!(accepted.output, Some(output.clone()));

            let limited_registry = text_registry(encoded_len - 1);
            let limited_catalog = limited_registry
                .visible_catalog(&authorization)
                .expect("catalog")
                .catalog;
            let mut limited_executor =
                YichenToolExecutor::new(TestAudit::default(), FixedClock(1_000));
            limited_executor
                .register_handler("yichen.test.execute", Box::new(StaticOutputHandler(output)))
                .expect("handler");
            let rejected = limited_executor.execute(
                &limited_registry,
                &authorization,
                &request(limited_catalog),
                TRACE_ID,
            );
            assert_eq!(rejected.status, YichenToolCallStatus::Failed);
            assert!(rejected.output.is_none());
            assert!(rejected.result_bytes.is_none());
            assert_eq!(
                rejected.error.expect("bounded error").code,
                "tool.output_too_large"
            );
        }
    }
}
