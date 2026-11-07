use std::sync::Mutex;

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ConfirmationBinding, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, Retryability, TraceContext, XingshiKnowledgeReviewAction,
    XingshiKnowledgeReviewBatchRequest, XingshiKnowledgeReviewBatchResult,
    XingshiKnowledgeReviewConfirmRequest, XingshiKnowledgeReviewPlan,
    XingshiKnowledgeReviewPlanRequest,
};
use yichen_xingshi_bridge::{
    PostgresXingshiKnowledgeStore, XingshiKnowledgeError, XingshiKnowledgeErrorKind,
};

use crate::ipc::{random_hex, unix_time_ms};

pub const KNOWLEDGE_REVIEW_PLAN_COMMAND: &str = "xingshi.knowledge_review_plan";
pub const KNOWLEDGE_REVIEW_CONFIRM_COMMAND: &str = "xingshi.knowledge_review_confirm";
const PLAN_LIFETIME_MS: u64 = 600_000;
const PLAN_VERSION: u16 = 1;
const TARGET_TYPE: &str = "xingshi.knowledge_review";

struct ActivePlan {
    workspace_id: String,
    plan: XingshiKnowledgeReviewPlan,
}

#[derive(Default)]
pub struct DesktopKnowledgeReviewState {
    active: Mutex<Option<ActivePlan>>,
}

impl DesktopKnowledgeReviewState {
    pub fn clear(&self) -> Result<(), &'static str> {
        *self
            .active
            .lock()
            .map_err(|_| "xingshi.knowledge_review_state_unavailable")? = None;
        Ok(())
    }

    pub fn plan(
        &self,
        request: CommandEnvelope<XingshiKnowledgeReviewPlanRequest>,
        workspace_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<XingshiKnowledgeReviewPlan>, &'static str> {
        let trace = validate_request(&request, KNOWLEDGE_REVIEW_PLAN_COMMAND)?;
        let Some(workspace_id) = workspace_id else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        request
            .payload
            .validate()
            .map_err(|_| "xingshi.knowledge_review_invalid")?;
        let created_at_unix_ms = unix_time_ms()?;
        let approved_count = request
            .payload
            .items
            .iter()
            .filter(|item| item.action == XingshiKnowledgeReviewAction::Approve)
            .count() as u32;
        let target_id = format!("knowledge-review-{}", random_hex(8)?);
        let plan = XingshiKnowledgeReviewPlan {
            confirmation: ConfirmationBinding {
                plan_id: random_hex(16)?,
                plan_version: PLAN_VERSION,
                target_type: TARGET_TYPE.to_owned(),
                target_id,
                expected_revision: None,
            },
            rejected_count: request.payload.items.len() as u32 - approved_count,
            approved_count,
            items: request.payload.items,
            created_at_unix_ms,
            expires_at_unix_ms: created_at_unix_ms.saturating_add(PLAN_LIFETIME_MS),
        };
        plan.validate()
            .map_err(|_| "xingshi.knowledge_review_plan_invalid")?;
        *self
            .active
            .lock()
            .map_err(|_| "xingshi.knowledge_review_state_unavailable")? = Some(ActivePlan {
            workspace_id: workspace_id.to_owned(),
            plan: plan.clone(),
        });
        CommandResponseEnvelope::succeeded(trace, request.command_id, plan)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn confirm(
        &self,
        request: CommandEnvelope<XingshiKnowledgeReviewConfirmRequest>,
        workspace_id: Option<&str>,
        store: Option<&PostgresXingshiKnowledgeStore>,
    ) -> Result<CommandResponseEnvelope<XingshiKnowledgeReviewBatchResult>, &'static str> {
        let trace = validate_request(&request, KNOWLEDGE_REVIEW_CONFIRM_COMMAND)?;
        let (Some(workspace_id), Some(store)) = (workspace_id, store) else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        let active = self
            .active
            .lock()
            .map_err(|_| "xingshi.knowledge_review_state_unavailable")?
            .take();
        let Some(active) = active else {
            return failed(
                trace,
                request.command_id,
                "xingshi.knowledge_review_plan_required",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            );
        };
        let now = unix_time_ms()?;
        if request.payload.validate().is_err()
            || active.workspace_id != workspace_id
            || active.plan.confirmation != request.payload.confirmation
            || now > active.plan.expires_at_unix_ms
        {
            return failed(
                trace,
                request.command_id,
                "xingshi.knowledge_review_plan_invalid",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            );
        }
        match store.review_batch(&XingshiKnowledgeReviewBatchRequest {
            workspace_id: workspace_id.to_owned(),
            items: active.plan.items,
            reviewed_at_unix_ms: now,
        }) {
            Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(error) => review_failure(trace, request.command_id, error),
        }
    }
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn review_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: XingshiKnowledgeError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (code, category, retryability) = match error.kind() {
        XingshiKnowledgeErrorKind::InvalidInput => (
            "xingshi.knowledge_review_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        XingshiKnowledgeErrorKind::StorageUnavailable => (
            "xingshi.knowledge_review_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Manual,
        ),
        _ => (
            "xingshi.knowledge_review_conflict",
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
        ),
    };
    failed(trace, command_id, code, category, retryability)
}

fn failed<T>(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}
