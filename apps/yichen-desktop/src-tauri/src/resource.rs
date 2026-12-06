use std::sync::Arc;

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ConfirmedResourceBoundary, ErrorCategory,
    ErrorEnvelope, ErrorSeverity, FilePreview, ResourceBoundaryConfirmRequest,
    ResourceBoundaryPreview, ResourceBoundaryPreviewRequest, ResourceIndexAuthorizationBatch,
    ResourceIndexAuthorizationConfirmRequest, ResourceIndexAuthorizationPlan,
    ResourceIndexAuthorizationPlanRequest, ResourceOpenLocalLocationRequest,
    ResourceOpenLocalLocationResult, ResourcePreviewRequest, Retryability, TraceContext,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};
use yichen_platform_windows::WindowsResourceLocationOpener;
use yichen_resource::{
    ResourceAccessError, ResourceAccessErrorKind, ResourceAccessService, ResourceBoundaryPlanner,
    ResourceBoundaryPlannerError, ResourceBoundaryPlannerErrorKind, ResourceLocationCache,
};
use yichen_xingshi_bridge::{
    PostgresXingshiResourceStore, ResourceIndexAuthorizationError,
    ResourceIndexAuthorizationErrorKind, ResourceIndexAuthorizationPlanner,
};

use crate::ipc::{random_hex, unix_time_ms};

pub const RESOURCE_BOUNDARY_PREVIEW_COMMAND: &str = "resource.boundary_preview";
pub const RESOURCE_BOUNDARY_CONFIRM_COMMAND: &str = "resource.boundary_confirm";
pub const RESOURCE_PREVIEW_COMMAND: &str = "resource.preview";
pub const RESOURCE_OPEN_LOCAL_LOCATION_COMMAND: &str = "resource.open_local_location";
pub const RESOURCE_INDEX_AUTHORIZATION_PLAN_COMMAND: &str = "resource.index_authorization_plan";
pub const RESOURCE_INDEX_AUTHORIZATION_CONFIRM_COMMAND: &str =
    "resource.index_authorization_confirm";

pub struct DesktopResourceState {
    planner: ResourceBoundaryPlanner,
    index_authorization: ResourceIndexAuthorizationPlanner,
    registry: Arc<ControlledFileRegistry>,
    locations: Arc<ResourceLocationCache>,
}

impl DesktopResourceState {
    #[must_use]
    pub fn new(registry: Arc<ControlledFileRegistry>) -> Self {
        Self {
            planner: ResourceBoundaryPlanner::new(Arc::clone(&registry)),
            index_authorization: ResourceIndexAuthorizationPlanner::default(),
            registry,
            locations: Arc::new(ResourceLocationCache::default()),
        }
    }

    pub fn handle_preview(
        &self,
        request: CommandEnvelope<ResourceBoundaryPreviewRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<ResourceBoundaryPreview>, &'static str> {
        let trace = validate_request(&request, RESOURCE_BOUNDARY_PREVIEW_COMMAND)?;
        let Some(person_id) = person_id else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "resource.scope_invalid")?;
        match self
            .planner
            .preview(request.payload, &scope, unix_time_ms()?)
        {
            Ok(preview) => CommandResponseEnvelope::succeeded(trace, request.command_id, preview)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(error) => planner_failure(trace, request.command_id, error),
        }
    }

    pub fn handle_confirm(
        &self,
        request: CommandEnvelope<ResourceBoundaryConfirmRequest>,
        person_id: Option<&str>,
    ) -> Result<CommandResponseEnvelope<ConfirmedResourceBoundary>, &'static str> {
        let trace = validate_request(&request, RESOURCE_BOUNDARY_CONFIRM_COMMAND)?;
        let Some(person_id) = person_id else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "resource.scope_invalid")?;
        match self
            .planner
            .confirm(request.payload, &scope, unix_time_ms()?)
        {
            Ok(confirmed) => {
                CommandResponseEnvelope::succeeded(trace, request.command_id, confirmed)
                    .map_err(|_| "desktop.response_envelope_unavailable")
            }
            Err(error) => planner_failure(trace, request.command_id, error),
        }
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        self.planner
            .clear()
            .map_err(|_| "resource.state_unavailable")?;
        self.index_authorization
            .clear()
            .map_err(|_| "resource.state_unavailable")?;
        self.locations
            .clear()
            .map_err(|_| "resource.state_unavailable")
    }

    #[must_use]
    pub fn tool_service(&self) -> yichen_resource::ResourceToolService {
        yichen_resource::ResourceToolService::new(
            Arc::clone(&self.registry),
            Arc::clone(&self.locations),
        )
    }

    #[must_use]
    pub fn text_source_service(&self) -> yichen_resource::ResourceTextSourceService {
        yichen_resource::ResourceTextSourceService::new(
            Arc::clone(&self.registry),
            Arc::clone(&self.locations),
        )
    }

    #[must_use]
    pub fn parse_artifact_service(&self) -> yichen_resource::ResourceParseArtifactService {
        yichen_resource::ResourceParseArtifactService::new(
            Arc::clone(&self.registry),
            Arc::clone(&self.locations),
        )
    }

    pub fn handle_index_authorization_plan(
        &self,
        request: CommandEnvelope<ResourceIndexAuthorizationPlanRequest>,
        workspace_id: Option<&str>,
        xingshi: Option<&PostgresXingshiResourceStore>,
    ) -> Result<CommandResponseEnvelope<ResourceIndexAuthorizationPlan>, &'static str> {
        let trace = validate_request(&request, RESOURCE_INDEX_AUTHORIZATION_PLAN_COMMAND)?;
        let (Some(workspace_id), Some(xingshi)) = (workspace_id, xingshi) else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        match self
            .index_authorization
            .plan(request.payload, workspace_id, xingshi, unix_time_ms()?)
        {
            Ok(plan) => CommandResponseEnvelope::succeeded(trace, request.command_id, plan)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(error) => index_authorization_failure(trace, request.command_id, error),
        }
    }

    pub fn handle_index_authorization_confirm(
        &self,
        request: CommandEnvelope<ResourceIndexAuthorizationConfirmRequest>,
        workspace_id: Option<&str>,
        xingshi: Option<&PostgresXingshiResourceStore>,
    ) -> Result<CommandResponseEnvelope<ResourceIndexAuthorizationBatch>, &'static str> {
        let trace = validate_request(&request, RESOURCE_INDEX_AUTHORIZATION_CONFIRM_COMMAND)?;
        let (Some(workspace_id), Some(xingshi)) = (workspace_id, xingshi) else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        match self.index_authorization.confirm(
            &request.payload,
            workspace_id,
            xingshi,
            unix_time_ms()?,
        ) {
            Ok(batch) => CommandResponseEnvelope::succeeded(trace, request.command_id, batch)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(error) => index_authorization_failure(trace, request.command_id, error),
        }
    }

    pub fn handle_file_preview(
        &self,
        request: CommandEnvelope<ResourcePreviewRequest>,
        person_id: Option<&str>,
        location_key: Option<&str>,
    ) -> Result<CommandResponseEnvelope<FilePreview>, &'static str> {
        let trace = validate_request(&request, RESOURCE_PREVIEW_COMMAND)?;
        let Some(person_id) = person_id else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        let Some(location_key) = location_key else {
            return failed(
                trace,
                request.command_id,
                "resource.local_location_unavailable",
                ErrorCategory::NotFound,
                Retryability::AfterCondition,
            );
        };
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "resource.scope_invalid")?;
        match ResourceAccessService::new(&self.registry, &self.locations).preview(
            &request.payload,
            location_key,
            &scope,
            unix_time_ms()?,
        ) {
            Ok(preview) => CommandResponseEnvelope::succeeded(trace, request.command_id, preview)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(error) => access_failure(trace, request.command_id, error),
        }
    }

    pub fn handle_open_local_location(
        &self,
        request: CommandEnvelope<ResourceOpenLocalLocationRequest>,
        person_id: Option<&str>,
        location_key: Option<&str>,
    ) -> Result<CommandResponseEnvelope<ResourceOpenLocalLocationResult>, &'static str> {
        let trace = validate_request(&request, RESOURCE_OPEN_LOCAL_LOCATION_COMMAND)?;
        let Some(person_id) = person_id else {
            return failed(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        };
        let Some(location_key) = location_key else {
            return failed(
                trace,
                request.command_id,
                "resource.local_location_unavailable",
                ErrorCategory::NotFound,
                Retryability::AfterCondition,
            );
        };
        request
            .payload
            .validate()
            .map_err(|_| "resource.open_request_invalid")?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "resource.scope_invalid")?;
        match ResourceAccessService::new(&self.registry, &self.locations).open_local_location(
            request.payload.resource_id,
            location_key,
            &scope,
            unix_time_ms()?,
            &WindowsResourceLocationOpener::new(),
        ) {
            Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
                .map_err(|_| "desktop.response_envelope_unavailable"),
            Err(error) => access_failure(trace, request.command_id, error),
        }
    }
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn planner_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: ResourceBoundaryPlannerError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (code, category, retryability) = match error.kind() {
        ResourceBoundaryPlannerErrorKind::InvalidRequest => (
            "resource.boundary_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        ResourceBoundaryPlannerErrorKind::ReferenceRejected => (
            "resource.reference_rejected",
            ErrorCategory::Authorization,
            Retryability::Never,
        ),
        ResourceBoundaryPlannerErrorKind::PreviewNotFound
        | ResourceBoundaryPlannerErrorKind::PreviewExpired => (
            "resource.preview_unavailable",
            ErrorCategory::NotFound,
            Retryability::Manual,
        ),
        ResourceBoundaryPlannerErrorKind::BindingMismatch => (
            "resource.confirmation_conflict",
            ErrorCategory::Conflict,
            Retryability::Manual,
        ),
        ResourceBoundaryPlannerErrorKind::CapacityReached => (
            "resource.preview_capacity_reached",
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
        ),
        ResourceBoundaryPlannerErrorKind::ClockInvalid
        | ResourceBoundaryPlannerErrorKind::RandomUnavailable
        | ResourceBoundaryPlannerErrorKind::StateUnavailable => (
            "resource.preview_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Manual,
        ),
    };
    failed(trace, command_id, code, category, retryability)
}

fn access_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: ResourceAccessError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (code, category, retryability) = match error.kind() {
        ResourceAccessErrorKind::InvalidRequest => (
            "resource.access_request_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        ResourceAccessErrorKind::LocalLocationUnavailable
        | ResourceAccessErrorKind::ReferenceRejected => (
            "resource.local_location_unavailable",
            ErrorCategory::NotFound,
            Retryability::AfterCondition,
        ),
        ResourceAccessErrorKind::PreviewUnavailable
        | ResourceAccessErrorKind::LaunchFailed
        | ResourceAccessErrorKind::StateUnavailable => (
            "resource.local_access_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Manual,
        ),
    };
    failed(trace, command_id, code, category, retryability)
}

fn index_authorization_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: ResourceIndexAuthorizationError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (code, category, retryability) = match error.kind() {
        ResourceIndexAuthorizationErrorKind::InvalidRequest => (
            "resource.index_authorization_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        ResourceIndexAuthorizationErrorKind::ScopeMismatch => (
            "resource.workspace_scope_mismatch",
            ErrorCategory::Authorization,
            Retryability::Never,
        ),
        ResourceIndexAuthorizationErrorKind::SelectionUnavailable
        | ResourceIndexAuthorizationErrorKind::PlanUnavailable
        | ResourceIndexAuthorizationErrorKind::PlanExpired => (
            "resource.index_authorization_unavailable",
            ErrorCategory::NotFound,
            Retryability::Manual,
        ),
        ResourceIndexAuthorizationErrorKind::BindingMismatch => (
            "resource.index_authorization_conflict",
            ErrorCategory::Conflict,
            Retryability::Manual,
        ),
        ResourceIndexAuthorizationErrorKind::CapacityReached => (
            "resource.index_authorization_capacity_reached",
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
        ),
        ResourceIndexAuthorizationErrorKind::StorageUnavailable
        | ResourceIndexAuthorizationErrorKind::StateUnavailable
        | ResourceIndexAuthorizationErrorKind::RandomUnavailable => (
            "resource.index_authorization_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Manual,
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
