use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability, YichenToolCallStatus,
};
use yichen_files::FileAccessScope;
use yichen_resource::{
    RESOURCE_ASSOCIATED_PREVIEW_TOOL_ID, RESOURCE_CREDENTIAL_READ_TOOL_ID,
    RESOURCE_FACTS_READ_TOOL_ID, RESOURCE_PRIMARY_PREVIEW_TOOL_ID, ResourceToolError,
    ResourceToolErrorKind, ResourceToolService,
};
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};

pub fn resource_tool_handlers(
    service: ResourceToolService,
) -> Vec<(&'static str, Box<dyn YichenToolHandler>)> {
    vec![
        (
            RESOURCE_ASSOCIATED_PREVIEW_TOOL_ID,
            Box::new(ResourceToolHandler::new(
                service.clone(),
                ResourceToolOperation::AssociatedPreview,
            )),
        ),
        (
            RESOURCE_CREDENTIAL_READ_TOOL_ID,
            Box::new(ResourceToolHandler::new(
                service.clone(),
                ResourceToolOperation::CredentialRead,
            )),
        ),
        (
            RESOURCE_FACTS_READ_TOOL_ID,
            Box::new(ResourceToolHandler::new(
                service.clone(),
                ResourceToolOperation::FactsRead,
            )),
        ),
        (
            RESOURCE_PRIMARY_PREVIEW_TOOL_ID,
            Box::new(ResourceToolHandler::new(
                service,
                ResourceToolOperation::PrimaryPreview,
            )),
        ),
    ]
}

#[derive(Clone, Copy)]
enum ResourceToolOperation {
    AssociatedPreview,
    CredentialRead,
    FactsRead,
    PrimaryPreview,
}

struct ResourceToolHandler {
    service: ResourceToolService,
    operation: ResourceToolOperation,
}

impl ResourceToolHandler {
    const fn new(service: ResourceToolService, operation: ResourceToolOperation) -> Self {
        Self { service, operation }
    }
}

impl YichenToolHandler for ResourceToolHandler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        let scope = match FileAccessScope::new(context.actor_id.clone(), None) {
            Ok(scope) => scope,
            Err(_) => return failure(context, ResourceToolErrorKind::InvalidRequest),
        };
        let now_unix_ms = match now_unix_ms() {
            Some(now) => now,
            None => return failure(context, ResourceToolErrorKind::InvalidRequest),
        };
        let result =
            match self.operation {
                ResourceToolOperation::CredentialRead => parse::<ResourceIdArguments>(arguments)
                    .and_then(|arguments| {
                        self.service
                            .credential(arguments.resource_id, &scope, now_unix_ms)
                            .and_then(|(credential, manifest)| {
                                serialize(json!({
                                    "credential": credential,
                                    "manifest": manifest,
                                }))
                            })
                    }),
                ResourceToolOperation::FactsRead => parse::<ResourceIdArguments>(arguments)
                    .and_then(|arguments| {
                        self.service
                            .facts(arguments.resource_id)
                            .and_then(|facts| serialize(json!({"facts": facts})))
                    }),
                ResourceToolOperation::PrimaryPreview => parse::<PreviewArguments>(arguments)
                    .and_then(|arguments| {
                        self.service
                            .primary_preview(
                                arguments.resource_id,
                                arguments.max_bytes,
                                &scope,
                                now_unix_ms,
                            )
                            .and_then(|preview| serialize(json!({"preview": preview})))
                    }),
                ResourceToolOperation::AssociatedPreview => {
                    parse::<AssociatedPreviewArguments>(arguments).and_then(|arguments| {
                        self.service
                            .associated_preview(
                                arguments.resource_id,
                                &arguments.association_id,
                                arguments.max_bytes,
                                &scope,
                                now_unix_ms,
                            )
                            .and_then(|(associated_file, preview)| {
                                serialize(json!({
                                    "associated_file": associated_file,
                                    "preview": preview,
                                }))
                            })
                    })
                }
            };
        match result {
            Ok(output) => YichenToolHandlerOutcome::Succeeded(output),
            Err(error) => failure(context, error.kind()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceIdArguments {
    resource_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewArguments {
    resource_id: u64,
    max_bytes: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssociatedPreviewArguments {
    resource_id: u64,
    association_id: String,
    max_bytes: u32,
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> Result<T, ResourceToolError> {
    serde_json::from_value(value.clone())
        .map_err(|_| ResourceToolError::new(ResourceToolErrorKind::InvalidRequest))
}

fn serialize(value: Value) -> Result<Value, ResourceToolError> {
    if value.is_object() {
        Ok(value)
    } else {
        Err(ResourceToolError::new(
            ResourceToolErrorKind::InvalidRequest,
        ))
    }
}

fn failure(
    context: &YichenToolExecutionContext,
    kind: ResourceToolErrorKind,
) -> YichenToolHandlerOutcome {
    let (code, category, retryability) = match kind {
        ResourceToolErrorKind::InvalidRequest => (
            "resource.tool_request_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        ResourceToolErrorKind::RefreshRequired => (
            "resource.refresh_required",
            ErrorCategory::DependencyUnavailable,
            Retryability::AfterCondition,
        ),
        ResourceToolErrorKind::ReferenceRejected => (
            "resource.reference_rejected",
            ErrorCategory::Authorization,
            Retryability::Never,
        ),
        ResourceToolErrorKind::CredentialUnavailable => (
            "resource.credential_unavailable",
            ErrorCategory::NotFound,
            Retryability::Manual,
        ),
        ResourceToolErrorKind::AssociatedFileUnavailable => (
            "resource.associated_file_unavailable",
            ErrorCategory::NotFound,
            Retryability::Manual,
        ),
        ResourceToolErrorKind::PreviewUnavailable => (
            "resource.preview_unavailable",
            ErrorCategory::DependencyUnavailable,
            Retryability::Manual,
        ),
    };
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        context.trace_id.clone(),
    )
    .expect("static resource tool error must be valid");
    YichenToolHandlerOutcome::Failed {
        status: YichenToolCallStatus::Failed,
        error,
    }
}

fn now_unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}
