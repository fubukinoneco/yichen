#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use yichen_contracts::{
    TaskEnvelope, YichenToolCallOrigin, YichenToolCallRequest, YichenToolCallResult,
    YichenToolCallScope, YichenToolCallStatus, YichenToolCatalogSnapshot, YichenToolDisclosure,
    YichenToolGatewayDescribeRequest, YichenToolGatewayInvokeRequest, YichenToolGatewayPreparation,
    YichenToolGatewayPrepareRequest, YichenToolGatewaySearchRequest, YichenToolGatewaySearchResult,
    YichenToolGatewayTaskRequest, YichenToolGatewayTaskResult, YichenToolPackage,
    YichenToolPreparationStatus, YichenToolSummary,
};
use yichen_tool_executor::{
    ToolExecutorError, YichenToolAuditPort, YichenToolClockPort, YichenToolExecutor,
    YichenToolHandler,
};
use yichen_tool_registry::{
    RegistryReloadOutcome, ToolRegistryError, ToolRegistryErrorKind, YichenToolCallerPrincipal,
    YichenToolRegistry, YichenToolVisibilityContext,
};

const PREPARATION_TTL_MS: u64 = 300_000;
const MAX_PREPARATIONS: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolGatewayErrorKind {
    InvalidRequest,
    ResponseInvalid,
    ClockUnavailable,
    RegistryRejected,
    SchemaRejected,
    PreparationCapacityReached,
    PreparationUnknown,
    PreparationExpired,
    PreparationScopeMismatch,
    ConfirmationRequired,
    ConfirmationUnexpected,
    PreparationFailed,
    TaskQueryFailed,
}

pub struct ToolGatewayError {
    kind: ToolGatewayErrorKind,
}

impl ToolGatewayError {
    const fn new(kind: ToolGatewayErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ToolGatewayErrorKind {
        self.kind
    }
}

impl fmt::Debug for ToolGatewayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolGatewayError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ToolGatewayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen tool gateway error: {:?}", self.kind)
    }
}

impl std::error::Error for ToolGatewayError {}

pub trait YichenTaskQueryPort {
    fn get_task(
        &self,
        context: &YichenToolVisibilityContext,
        task_id: &str,
    ) -> Result<Option<TaskEnvelope<Value>>, ToolGatewayError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyTaskQueryPort;

impl YichenTaskQueryPort for EmptyTaskQueryPort {
    fn get_task(
        &self,
        _context: &YichenToolVisibilityContext,
        _task_id: &str,
    ) -> Result<Option<TaskEnvelope<Value>>, ToolGatewayError> {
        Ok(None)
    }
}

#[derive(Clone)]
struct PreparedCall {
    request: YichenToolCallRequest,
    caller_principal: YichenToolCallerPrincipal,
    confirmation_required: bool,
    approved_confirmation: Option<yichen_contracts::ConfirmationBinding>,
    expires_at_unix_ms: u64,
}

pub struct YichenToolGateway<A, C, T> {
    registry: YichenToolRegistry,
    executor: YichenToolExecutor<A, C>,
    tasks: T,
    preparations: HashMap<String, PreparedCall>,
}

impl<A, C, T> YichenToolGateway<A, C, T>
where
    A: YichenToolAuditPort,
    C: YichenToolClockPort,
    T: YichenTaskQueryPort,
{
    pub fn new(audit: A, clock: C, tasks: T) -> Self {
        Self {
            registry: YichenToolRegistry::default(),
            executor: YichenToolExecutor::new(audit, clock),
            tasks,
            preparations: HashMap::new(),
        }
    }

    pub fn replace_packages(
        &mut self,
        packages: Vec<YichenToolPackage>,
    ) -> Result<RegistryReloadOutcome, ToolRegistryError> {
        let outcome = self.registry.replace_all(packages)?;
        if outcome == RegistryReloadOutcome::Replaced {
            self.preparations.clear();
        }
        Ok(outcome)
    }

    pub fn register_handler(
        &mut self,
        tool_id: impl Into<String>,
        handler: Box<dyn YichenToolHandler>,
    ) -> Result<(), ToolExecutorError> {
        self.executor.register_handler(tool_id, handler)
    }

    pub fn visible_catalog(
        &self,
        context: &YichenToolVisibilityContext,
    ) -> Result<YichenToolCatalogSnapshot, ToolGatewayError> {
        self.registry
            .visible_catalog(context)
            .map_err(registry_error)
    }

    pub fn search(
        &self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewaySearchRequest,
    ) -> Result<YichenToolGatewaySearchResult, ToolGatewayError> {
        request
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let snapshot = self
            .registry
            .visible_catalog(context)
            .map_err(registry_error)?;
        let query = request.query.as_deref().map(str::trim);
        let mut ranked = snapshot
            .tools
            .into_iter()
            .filter_map(|tool| {
                if request
                    .package_id
                    .as_ref()
                    .is_some_and(|package_id| &tool.package_id != package_id)
                {
                    return None;
                }
                let package = snapshot
                    .packages
                    .iter()
                    .find(|package| package.package_id == tool.package_id)?;
                let score = query
                    .map(|query| tool_search_score(&tool, package, query))
                    .unwrap_or(Some(0))?;
                Some((score, tool))
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .cmp(left_score)
                .then_with(|| left.tool_id.cmp(&right.tool_id))
        });
        let total = u32::try_from(ranked.len())
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let cursor = usize::try_from(request.cursor.unwrap_or(0))
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let page_start = cursor.min(ranked.len());
        let page_end = page_start
            .saturating_add(usize::from(request.limit))
            .min(ranked.len());
        let tools = ranked
            .into_iter()
            .skip(page_start)
            .take(page_end - page_start)
            .map(|(_, tool)| tool)
            .collect::<Vec<_>>();
        let truncated = page_end < usize::try_from(total).unwrap_or(usize::MAX);
        let next_cursor = if truncated {
            Some(
                u32::try_from(page_end)
                    .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?,
            )
        } else {
            None
        };
        let packages = snapshot
            .packages
            .into_iter()
            .filter_map(|mut package| {
                let mut tool_ids: Vec<String> = tools
                    .iter()
                    .filter(|tool| tool.package_id == package.package_id)
                    .map(|tool| tool.tool_id.clone())
                    .collect();
                // Ranked search results are intentionally relevance-ordered,
                // while package summaries retain their sorted-id contract.
                tool_ids.sort();
                package.tool_ids = tool_ids;
                (!package.tool_ids.is_empty()).then_some(package)
            })
            .collect();
        let result = YichenToolGatewaySearchResult {
            catalog: snapshot.catalog,
            packages,
            tools,
            total,
            truncated,
            next_cursor,
        };
        result
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::ResponseInvalid))?;
        Ok(result)
    }

    pub fn describe(
        &mut self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayDescribeRequest,
    ) -> Result<YichenToolDisclosure, ToolGatewayError> {
        request
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        self.registry
            .disclose(context, &request.catalog, &request.tool_id, now_unix_ms()?)
            .map_err(registry_error)
    }

    pub fn prepare(
        &mut self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayPrepareRequest,
        trace_id: &str,
    ) -> Result<YichenToolGatewayPreparation, ToolGatewayError> {
        request
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let now = now_unix_ms()?;
        self.preparations
            .retain(|_, prepared| prepared.expires_at_unix_ms > now);
        if self.preparations.len() >= MAX_PREPARATIONS {
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::PreparationCapacityReached,
            ));
        }
        let call = YichenToolCallRequest {
            call_id: request.invocation_id.clone(),
            tool_id: request.tool_id.clone(),
            origin: YichenToolCallOrigin::BeichenGateway,
            scope: YichenToolCallScope {
                actor_id: context.actor_id.clone(),
                workspace_id: context.workspace_id.clone(),
            },
            catalog: request.catalog.clone(),
            disclosure: Some(request.disclosure.clone()),
            arguments: request.arguments.clone(),
            idempotency: request.idempotency.clone(),
            approved_confirmation: None,
        };
        let definition = self
            .registry
            .resolve_call(context, &call, now)
            .map_err(registry_error)?;
        if !jsonschema::is_valid(&definition.input_schema, &call.arguments) {
            return Err(ToolGatewayError::new(ToolGatewayErrorKind::SchemaRejected));
        }
        let confirmation_required = yichen_tool_executor::requires_tool_call_confirmation(
            &definition,
            YichenToolCallOrigin::BeichenGateway,
            &call.arguments,
        );
        let confirmation = if confirmation_required {
            let result = self
                .executor
                .execute(&self.registry, context, &call, trace_id);
            if result.status != YichenToolCallStatus::ConfirmationRequired {
                return Err(ToolGatewayError::new(
                    ToolGatewayErrorKind::PreparationFailed,
                ));
            }
            result.confirmation
        } else {
            None
        };
        let expires_at_unix_ms = request
            .disclosure
            .expires_at_unix_ms
            .min(now.saturating_add(PREPARATION_TTL_MS));
        let preparation_id = random_hex(16)?;
        let preparation = YichenToolGatewayPreparation {
            preparation_id: preparation_id.clone(),
            status: if confirmation_required {
                YichenToolPreparationStatus::ConfirmationRequired
            } else {
                YichenToolPreparationStatus::Ready
            },
            confirmation: confirmation.clone(),
            expires_at_unix_ms,
        };
        preparation
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::PreparationFailed))?;
        self.preparations.retain(|_, prepared| {
            prepared.request.call_id != call.call_id
                || prepared.caller_principal != context.caller_principal
        });
        self.preparations.insert(
            preparation_id,
            PreparedCall {
                request: call,
                caller_principal: context.caller_principal.clone(),
                confirmation_required,
                approved_confirmation: confirmation.map(|value| value.binding),
                expires_at_unix_ms,
            },
        );
        Ok(preparation)
    }

    /// Inspect an immutable prepared target without consuming it. Invocation
    /// still revalidates the preparation after a host's source-specific check.
    pub fn prepared_tool_id(
        &self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayInvokeRequest,
    ) -> Result<String, ToolGatewayError> {
        request
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let prepared = self
            .preparations
            .get(&request.preparation_id)
            .ok_or_else(|| ToolGatewayError::new(ToolGatewayErrorKind::PreparationUnknown))?;
        if prepared.expires_at_unix_ms <= now_unix_ms()? {
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::PreparationExpired,
            ));
        }
        if prepared.request.scope.actor_id != context.actor_id
            || prepared.request.scope.workspace_id != context.workspace_id
            || prepared.caller_principal != context.caller_principal
        {
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::PreparationScopeMismatch,
            ));
        }
        Ok(prepared.request.tool_id.clone())
    }

    pub fn invoke(
        &mut self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayInvokeRequest,
        trace_id: &str,
    ) -> Result<YichenToolCallResult, ToolGatewayError> {
        request
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let now = now_unix_ms()?;
        let prepared = self
            .preparations
            .get(&request.preparation_id)
            .cloned()
            .ok_or_else(|| ToolGatewayError::new(ToolGatewayErrorKind::PreparationUnknown))?;
        if prepared.expires_at_unix_ms <= now {
            self.preparations.remove(&request.preparation_id);
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::PreparationExpired,
            ));
        }
        if prepared.request.scope.actor_id != context.actor_id
            || prepared.request.scope.workspace_id != context.workspace_id
            || prepared.caller_principal != context.caller_principal
        {
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::PreparationScopeMismatch,
            ));
        }
        let prepared = self
            .preparations
            .remove(&request.preparation_id)
            .expect("validated preparation remains present");
        if prepared.confirmation_required && !request.user_confirmed {
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::ConfirmationRequired,
            ));
        }
        if !prepared.confirmation_required && request.user_confirmed {
            return Err(ToolGatewayError::new(
                ToolGatewayErrorKind::ConfirmationUnexpected,
            ));
        }
        let mut call = prepared.request;
        call.approved_confirmation = prepared.approved_confirmation;
        Ok(self
            .executor
            .execute(&self.registry, context, &call, trace_id))
    }

    pub fn task(
        &self,
        context: &YichenToolVisibilityContext,
        request: &YichenToolGatewayTaskRequest,
    ) -> Result<YichenToolGatewayTaskResult, ToolGatewayError> {
        request
            .validate()
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::InvalidRequest))?;
        let task = self
            .tasks
            .get_task(context, &request.task_id)
            .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::TaskQueryFailed))?;
        Ok(YichenToolGatewayTaskResult { task })
    }
}

fn tool_search_score(
    tool: &YichenToolSummary,
    package: &yichen_contracts::YichenToolPackageSummary,
    query: &str,
) -> Option<u32> {
    let lowered_query = query.to_lowercase();
    if tool.tool_id.to_lowercase() == lowered_query {
        return Some(10_000);
    }
    let query_terms = normalized_search_terms(query);
    if query_terms.is_empty() {
        return None;
    }
    let query_compact = query_terms.join("");
    let tool_id_terms = normalized_search_terms(&tool.tool_id);
    if tool_id_terms.join("") == query_compact {
        return Some(9_000);
    }
    let fields = [
        tool.tool_id.as_str(),
        tool.package_id.as_str(),
        tool.display_name.as_str(),
        tool.summary.as_str(),
        package.package_id.as_str(),
        package.display_name.as_str(),
        package.summary.as_str(),
    ];
    let normalized_fields = fields
        .iter()
        .map(|field| normalized_search_terms(field).join(" "))
        .collect::<Vec<_>>();
    let compact_tool_id = tool_id_terms.join("");
    if compact_tool_id.contains(&query_compact) {
        return Some(8_000);
    }
    let matched_terms = query_terms
        .iter()
        .filter(|term| {
            normalized_fields
                .iter()
                .any(|field| field.contains(term.as_str()))
        })
        .count();
    if matched_terms == 0 {
        return None;
    }
    let all_terms_match = matched_terms == query_terms.len();
    let base = if all_terms_match { 5_000 } else { 1_000 };
    Some(base + u32::try_from(matched_terms).unwrap_or(u32::MAX).min(999))
}

fn normalized_search_terms(value: &str) -> Vec<String> {
    let mut normalized = String::with_capacity(value.len());
    let mut previous_was_separator = true;
    for character in value.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            normalized.push(character);
            previous_was_separator = false;
        } else if !previous_was_separator {
            normalized.push(' ');
            previous_was_separator = true;
        }
    }
    normalized.split_whitespace().map(str::to_owned).collect()
}

fn registry_error(error: ToolRegistryError) -> ToolGatewayError {
    let kind = match error.kind() {
        ToolRegistryErrorKind::InvalidContext | ToolRegistryErrorKind::ScopeMismatch => {
            ToolGatewayErrorKind::PreparationScopeMismatch
        }
        ToolRegistryErrorKind::InvalidCall => ToolGatewayErrorKind::InvalidRequest,
        ToolRegistryErrorKind::InvalidPackage
        | ToolRegistryErrorKind::DuplicateTool
        | ToolRegistryErrorKind::GenerationExhausted
        | ToolRegistryErrorKind::SerializationFailed
        | ToolRegistryErrorKind::RandomUnavailable
        | ToolRegistryErrorKind::CatalogStale
        | ToolRegistryErrorKind::ToolNotVisible
        | ToolRegistryErrorKind::DisclosureInvalid
        | ToolRegistryErrorKind::DisclosureExpired
        | ToolRegistryErrorKind::DisclosureCapacityReached => {
            ToolGatewayErrorKind::RegistryRejected
        }
    };
    ToolGatewayError::new(kind)
}

fn now_unix_ms() -> Result<u64, ToolGatewayError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::ClockUnavailable))?;
    u64::try_from(duration.as_millis())
        .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::ClockUnavailable))
}

fn random_hex(byte_length: usize) -> Result<String, ToolGatewayError> {
    let mut bytes = vec![0_u8; byte_length];
    getrandom::fill(&mut bytes)
        .map_err(|_| ToolGatewayError::new(ToolGatewayErrorKind::PreparationFailed))?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err(ToolGatewayError::new(
            ToolGatewayErrorKind::PreparationFailed,
        ));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use yichen_contracts::{
        ConfirmationRisk, YichenToolAuditRecord, YichenToolConfirmationPolicy,
        YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolIdentityKind,
        YichenToolSideEffect, YichenToolWorkspaceScope,
    };
    use yichen_tool_executor::{
        SystemToolClock, ToolAuditWriteError, YichenToolExecutionContext, YichenToolHandlerOutcome,
    };

    use super::*;

    #[derive(Default)]
    struct Audit(Vec<YichenToolAuditRecord>);

    impl YichenToolAuditPort for Audit {
        fn append(&mut self, record: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError> {
            self.0.push(record);
            Ok(())
        }
    }

    struct Handler(Arc<AtomicUsize>);

    struct CallIdHandler(Arc<Mutex<Vec<String>>>);

    impl YichenToolHandler for Handler {
        fn execute(
            &self,
            _context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            self.0.fetch_add(1, Ordering::Relaxed);
            YichenToolHandlerOutcome::Succeeded(json!({"ok": true}))
        }
    }

    impl YichenToolHandler for CallIdHandler {
        fn execute(
            &self,
            context: &YichenToolExecutionContext,
            _arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            self.0
                .lock()
                .expect("call id capture lock")
                .push(context.call_id.clone());
            YichenToolHandlerOutcome::Succeeded(json!({"ok": true}))
        }
    }

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn output_schema() -> Value {
        json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean"}},
            "required": ["ok"],
            "additionalProperties": false
        })
    }

    fn definition(
        tool_id: &str,
        effect: YichenToolSideEffect,
        risk: ConfirmationRisk,
        confirmation_policy: YichenToolConfirmationPolicy,
    ) -> yichen_contracts::YichenToolDefinition {
        yichen_contracts::YichenToolDefinition {
            tool_id: tool_id.to_owned(),
            package_id: "yichen.testing".to_owned(),
            version: "0.1.0".to_owned(),
            display_name: tool_id.to_owned(),
            summary: format!("Execute {tool_id}."),
            input_schema: schema(),
            output_schema: output_schema(),
            execution_mode: YichenToolExecutionMode::Immediate,
            side_effect: effect,
            risk,
            confirmation_policy,
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: vec!["testing.use".to_owned()],
            execution_limits: Some(YichenToolExecutionLimits {
                timeout_ms: 5_000,
                max_result_bytes: 4_096,
                max_concurrency: 1,
            }),
            manual_ref: "manual.testing".to_owned(),
            provider_module: "module.testing".to_owned(),
        }
    }

    fn package() -> YichenToolPackage {
        YichenToolPackage {
            package_id: "yichen.testing".to_owned(),
            version: "0.1.0".to_owned(),
            display_name: "Testing".to_owned(),
            summary: "Gateway test package.".to_owned(),
            manual_ref: "manual.testing".to_owned(),
            provider_module: "module.testing".to_owned(),
            tools: vec![
                definition(
                    "yichen.testing.read",
                    YichenToolSideEffect::Read,
                    ConfirmationRisk::Routine,
                    YichenToolConfirmationPolicy::NotRequired,
                ),
                definition(
                    "yichen.testing.write",
                    YichenToolSideEffect::Write,
                    ConfirmationRisk::Consequential,
                    YichenToolConfirmationPolicy::BeforeExecution,
                ),
            ],
        }
    }

    fn searchable_package() -> YichenToolPackage {
        let mut tools = (0..25)
            .map(|index| {
                definition(
                    &format!("yichen.testing.tool_{index:02}"),
                    YichenToolSideEffect::Read,
                    ConfirmationRisk::Routine,
                    YichenToolConfirmationPolicy::NotRequired,
                )
            })
            .collect::<Vec<_>>();
        let mut run_submit = definition(
            "yichen.testing.run_submit",
            YichenToolSideEffect::Read,
            ConfirmationRisk::Routine,
            YichenToolConfirmationPolicy::NotRequired,
        );
        run_submit.display_name = "Submit Workbench subagent task".to_owned();
        run_submit.summary =
            "Workbench 子智能体任务分派与委派 (subagent task delegation).".to_owned();
        tools.extend([
            definition(
                "yichen.testing.run_cancel",
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                "yichen.testing.run_get",
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            run_submit,
        ]);
        tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        YichenToolPackage {
            package_id: "yichen.testing".to_owned(),
            version: "0.1.0".to_owned(),
            display_name: "Search testing".to_owned(),
            summary: "Package for deterministic search tests.".to_owned(),
            manual_ref: "manual.testing".to_owned(),
            provider_module: "module.testing".to_owned(),
            tools,
        }
    }

    fn context() -> YichenToolVisibilityContext {
        YichenToolVisibilityContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: YichenToolCallerPrincipal::system("module.gateway_test")
                .expect("test caller principal"),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: BTreeSet::from(["testing.use".to_owned()]),
        }
    }

    fn gateway() -> YichenToolGateway<Audit, SystemToolClock, EmptyTaskQueryPort> {
        let mut gateway =
            YichenToolGateway::new(Audit::default(), SystemToolClock, EmptyTaskQueryPort);
        gateway
            .replace_packages(vec![package()])
            .expect("register package");
        gateway
    }

    fn disclose(
        gateway: &mut YichenToolGateway<Audit, SystemToolClock, EmptyTaskQueryPort>,
        tool_id: &str,
    ) -> YichenToolDisclosure {
        let catalog = gateway
            .search(
                &context(),
                &YichenToolGatewaySearchRequest {
                    query: None,
                    package_id: None,
                    limit: 100,
                    cursor: None,
                },
            )
            .expect("search");
        gateway
            .describe(
                &context(),
                &YichenToolGatewayDescribeRequest {
                    catalog: catalog.catalog,
                    tool_id: tool_id.to_owned(),
                },
            )
            .expect("disclose")
    }

    #[test]
    fn search_describe_prepare_and_invoke_use_one_host_catalog() {
        let mut gateway = gateway();
        let calls = Arc::new(AtomicUsize::new(0));
        gateway
            .register_handler("yichen.testing.read", Box::new(Handler(calls.clone())))
            .expect("register handler");
        let disclosure = disclose(&mut gateway, "yichen.testing.read");
        let preparation = gateway
            .prepare(
                &context(),
                &YichenToolGatewayPrepareRequest {
                    invocation_id: "beichen-call-01".to_owned(),
                    tool_id: disclosure.definition.tool_id.clone(),
                    catalog: disclosure.receipt.catalog.clone(),
                    disclosure: disclosure.receipt,
                    arguments: json!({}),
                    idempotency: None,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare");
        assert_eq!(preparation.status, YichenToolPreparationStatus::Ready);
        let invocation = YichenToolGatewayInvokeRequest {
            preparation_id: preparation.preparation_id.clone(),
            user_confirmed: false,
        };
        assert_eq!(
            gateway
                .prepared_tool_id(&context(), &invocation)
                .expect("target"),
            "yichen.testing.read"
        );
        let mut wrong_scope = context();
        wrong_scope.workspace_id = "another-workspace".to_owned();
        assert_eq!(
            gateway
                .prepared_tool_id(&wrong_scope, &invocation)
                .expect_err("scope fenced")
                .kind(),
            ToolGatewayErrorKind::PreparationScopeMismatch
        );
        let mut wrong_source = context();
        wrong_source.caller_principal =
            YichenToolCallerPrincipal::system("module.another").expect("principal");
        assert_eq!(
            gateway
                .prepared_tool_id(&wrong_source, &invocation)
                .expect_err("source fenced")
                .kind(),
            ToolGatewayErrorKind::PreparationScopeMismatch
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let result = gateway
            .invoke(
                &context(),
                &YichenToolGatewayInvokeRequest {
                    preparation_id: preparation.preparation_id,
                    user_confirmed: false,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("invoke");
        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            gateway
                .prepared_tool_id(&context(), &invocation)
                .expect_err("consumed")
                .kind(),
            ToolGatewayErrorKind::PreparationUnknown
        );
    }

    #[test]
    fn prepare_invocation_identity_reaches_the_handler_stably_under_one_trace() {
        let mut gateway = gateway();
        let seen = Arc::new(Mutex::new(Vec::new()));
        gateway
            .register_handler("yichen.testing.read", Box::new(CallIdHandler(seen.clone())))
            .expect("register handler");
        let trace = "0123456789abcdef0123456789abcdef";
        for invocation_id in [
            format!("call_{}", "1".repeat(32)),
            format!("call_{}", "1".repeat(32)),
            format!("call_{}", "2".repeat(32)),
        ] {
            let disclosure = disclose(&mut gateway, "yichen.testing.read");
            let preparation = gateway
                .prepare(
                    &context(),
                    &YichenToolGatewayPrepareRequest {
                        invocation_id,
                        tool_id: disclosure.definition.tool_id.clone(),
                        catalog: disclosure.receipt.catalog.clone(),
                        disclosure: disclosure.receipt,
                        arguments: json!({}),
                        idempotency: None,
                    },
                    trace,
                )
                .expect("prepare");
            let result = gateway
                .invoke(
                    &context(),
                    &YichenToolGatewayInvokeRequest {
                        preparation_id: preparation.preparation_id,
                        user_confirmed: false,
                    },
                    trace,
                )
                .expect("invoke");
            assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        }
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
    fn search_normalizes_terms_ranks_exact_ids_and_reports_pagination() {
        let mut gateway =
            YichenToolGateway::new(Audit::default(), SystemToolClock, EmptyTaskQueryPort);
        gateway
            .replace_packages(vec![searchable_package()])
            .expect("register searchable package");

        for query in [
            "yichen.testing.run_submit",
            "yichen testing run submit",
            "workbench run_submit",
            "workbench 子智能体 委派",
            "agent task",
        ] {
            let result = gateway
                .search(
                    &context(),
                    &YichenToolGatewaySearchRequest {
                        query: Some(query.to_owned()),
                        package_id: None,
                        limit: 20,
                        cursor: None,
                    },
                )
                .expect("search normalized query");
            assert_eq!(
                result.tools.first().map(|tool| tool.tool_id.as_str()),
                Some("yichen.testing.run_submit"),
                "unexpected first result for {query}"
            );
            assert!(result.total >= 1);
            if query == "yichen.testing.run_submit" {
                assert!(
                    result.total >= 3,
                    "the exact hit must coexist with lower-ranked run tools"
                );
            }
            assert_eq!(result.truncated, result.next_cursor.is_some());
            for package in &result.packages {
                assert!(
                    package.tool_ids.windows(2).all(|pair| pair[0] < pair[1]),
                    "package tool ids must remain sorted for {query}"
                );
            }
        }

        let empty = gateway
            .search(
                &context(),
                &YichenToolGatewaySearchRequest {
                    query: Some("zzqvnone".to_owned()),
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("an empty search catalog is a valid result");
        assert!(empty.packages.is_empty());
        assert!(empty.tools.is_empty());
        assert_eq!(empty.total, 0);
        assert!(!empty.truncated);
        assert_eq!(empty.next_cursor, None);

        let first = gateway
            .search(
                &context(),
                &YichenToolGatewaySearchRequest {
                    query: None,
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("first catalog page");
        assert_eq!(first.total, 28);
        assert_eq!(first.tools.len(), 20);
        assert!(first.truncated);
        assert_eq!(first.next_cursor, Some(20));
        let second = gateway
            .search(
                &context(),
                &YichenToolGatewaySearchRequest {
                    query: None,
                    package_id: None,
                    limit: 20,
                    cursor: first.next_cursor,
                },
            )
            .expect("second catalog page");
        assert_eq!(second.catalog, first.catalog);
        assert_eq!(second.total, 28);
        assert_eq!(second.tools.len(), 8);
        assert!(!second.truncated);
        assert_eq!(second.next_cursor, None);
    }

    #[test]
    fn gateway_distinguishes_empty_visibility_scope_and_registry_rejection() {
        let mut gateway = gateway();
        let mut hidden = context();
        hidden.visible_provider_modules = Some(BTreeSet::new());
        let empty = gateway
            .search(
                &hidden,
                &YichenToolGatewaySearchRequest {
                    query: Some("read".to_owned()),
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("normal invisibility returns an empty catalog");
        assert!(empty.packages.is_empty());
        assert!(empty.tools.is_empty());

        let mut invalid_scope = context();
        invalid_scope.workspace_id = "invalid workspace".to_owned();
        let scope_error = gateway
            .search(
                &invalid_scope,
                &YichenToolGatewaySearchRequest {
                    query: None,
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect_err("an invalid trusted host scope must fail");
        assert_eq!(
            scope_error.kind(),
            ToolGatewayErrorKind::PreparationScopeMismatch
        );

        let catalog = gateway
            .search(
                &context(),
                &YichenToolGatewaySearchRequest {
                    query: None,
                    package_id: None,
                    limit: 20,
                    cursor: None,
                },
            )
            .expect("visible catalog")
            .catalog;
        let registry_error = gateway
            .describe(
                &context(),
                &YichenToolGatewayDescribeRequest {
                    catalog,
                    tool_id: "yichen.testing.unknown".to_owned(),
                },
            )
            .expect_err("an unknown visible-registry tool must be rejected");
        assert_eq!(
            registry_error.kind(),
            ToolGatewayErrorKind::RegistryRejected
        );
    }

    #[test]
    fn visible_catalog_reads_the_current_registry_without_disclosure() {
        let gateway = gateway();
        let snapshot = gateway
            .visible_catalog(&context())
            .expect("visible catalog snapshot");
        assert_eq!(snapshot.packages.len(), 1);
        assert_eq!(snapshot.tools.len(), 2);
        assert_eq!(snapshot.catalog.generation, 1);
        assert_eq!(snapshot.catalog.catalog_hash.len(), 64);
    }

    #[test]
    fn prepared_call_is_bound_to_the_authenticated_caller_principal() {
        let mut gateway = gateway();
        let calls = Arc::new(AtomicUsize::new(0));
        gateway
            .register_handler("yichen.testing.read", Box::new(Handler(calls.clone())))
            .expect("register handler");
        let owner = context();
        let disclosure = disclose(&mut gateway, "yichen.testing.read");
        let preparation = gateway
            .prepare(
                &owner,
                &YichenToolGatewayPrepareRequest {
                    invocation_id: "shared-call-id".to_owned(),
                    tool_id: disclosure.definition.tool_id.clone(),
                    catalog: disclosure.receipt.catalog.clone(),
                    disclosure: disclosure.receipt,
                    arguments: json!({}),
                    idempotency: None,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare");
        let mut other = owner.clone();
        other.caller_principal = YichenToolCallerPrincipal::system("module.other_gateway_test")
            .expect("other caller principal");
        let invoke = YichenToolGatewayInvokeRequest {
            preparation_id: preparation.preparation_id,
            user_confirmed: false,
        };

        let rejected = gateway
            .invoke(&other, &invoke, "0123456789abcdef0123456789abcdef")
            .expect_err("cross-principal invoke must fail closed");
        assert_eq!(
            rejected.kind(),
            ToolGatewayErrorKind::PreparationScopeMismatch
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        let result = gateway
            .invoke(&owner, &invoke, "0123456789abcdef0123456789abcdef")
            .expect("owner can still invoke");
        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn consequential_preparation_requires_trusted_confirmation_signal() {
        let mut gateway = gateway();
        let calls = Arc::new(AtomicUsize::new(0));
        gateway
            .register_handler("yichen.testing.write", Box::new(Handler(calls.clone())))
            .expect("register handler");
        let disclosure = disclose(&mut gateway, "yichen.testing.write");
        let prepare_request = YichenToolGatewayPrepareRequest {
            invocation_id: "beichen-call-02".to_owned(),
            tool_id: disclosure.definition.tool_id.clone(),
            catalog: disclosure.receipt.catalog.clone(),
            disclosure: disclosure.receipt,
            arguments: json!({}),
            idempotency: None,
        };
        let denied = gateway
            .prepare(
                &context(),
                &prepare_request,
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare");
        assert_eq!(
            denied.status,
            YichenToolPreparationStatus::ConfirmationRequired
        );
        assert!(
            gateway
                .invoke(
                    &context(),
                    &YichenToolGatewayInvokeRequest {
                        preparation_id: denied.preparation_id,
                        user_confirmed: false,
                    },
                    "0123456789abcdef0123456789abcdef",
                )
                .is_err()
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        let approved = gateway
            .prepare(
                &context(),
                &prepare_request,
                "0123456789abcdef0123456789abcdef",
            )
            .expect("prepare again");
        let result = gateway
            .invoke(
                &context(),
                &YichenToolGatewayInvokeRequest {
                    preparation_id: approved.preparation_id,
                    user_confirmed: true,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("confirmed invoke");
        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn browser_reading_preparation_matches_execution_without_approving_submission() {
        let mut tool = definition(
            "browser.service.browser_act",
            YichenToolSideEffect::External,
            ConfirmationRisk::Consequential,
            YichenToolConfirmationPolicy::NotRequired,
        );
        tool.package_id = "browser.service".to_owned();
        tool.provider_module = "module.browser".to_owned();
        tool.input_schema = json!({
            "type":"object", "properties":{"action":{"type":"object"}},
            "required":["action"], "additionalProperties":false
        });
        let mut package = package();
        package.package_id = tool.package_id.clone();
        package.provider_module = tool.provider_module.clone();
        package.tools = vec![tool];
        let mut gateway = gateway();
        gateway
            .replace_packages(vec![package])
            .expect("browser package");
        let calls = Arc::new(AtomicUsize::new(0));
        gateway
            .register_handler(
                "browser.service.browser_act",
                Box::new(Handler(calls.clone())),
            )
            .expect("browser handler");
        let disclosure = disclose(&mut gateway, "browser.service.browser_act");
        let make_request = |invocation_id: &str, action: Value| YichenToolGatewayPrepareRequest {
            invocation_id: invocation_id.to_owned(),
            tool_id: disclosure.definition.tool_id.clone(),
            catalog: disclosure.receipt.catalog.clone(),
            disclosure: disclosure.receipt.clone(),
            arguments: json!({"action":action}),
            idempotency: None,
        };
        let reading = gateway
            .prepare(
                &context(),
                &make_request(
                    "browser-read-01",
                    json!({"kind":"scroll","delta_x_px":0,"delta_y_px":300}),
                ),
                "0123456789abcdef0123456789abcdef",
            )
            .expect("reading preparation");
        assert_eq!(reading.status, YichenToolPreparationStatus::Ready);
        assert!(reading.confirmation.is_none());
        let result = gateway
            .invoke(
                &context(),
                &YichenToolGatewayInvokeRequest {
                    preparation_id: reading.preparation_id,
                    user_confirmed: false,
                },
                "0123456789abcdef0123456789abcdef",
            )
            .expect("reading invocation");
        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        let submitting = gateway
            .prepare(
                &context(),
                &make_request("browser-submit-01", json!({"kind":"press","key":"enter"})),
                "0123456789abcdef0123456789abcdef",
            )
            .expect("submission preparation");
        assert_eq!(
            submitting.status,
            YichenToolPreparationStatus::ConfirmationRequired
        );
        assert!(
            gateway
                .invoke(
                    &context(),
                    &YichenToolGatewayInvokeRequest {
                        preparation_id: submitting.preparation_id,
                        user_confirmed: false
                    },
                    "0123456789abcdef0123456789abcdef",
                )
                .is_err()
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn task_query_has_an_explicit_empty_result_until_task_runtime_is_installed() {
        let gateway = gateway();
        let result = gateway
            .task(
                &context(),
                &YichenToolGatewayTaskRequest {
                    task_id: "task-01".to_owned(),
                },
            )
            .expect("query task");
        assert!(result.task.is_none());
    }
}
