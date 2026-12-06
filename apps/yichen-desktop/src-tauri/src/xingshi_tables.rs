use yichen_contracts::{
    CollectionQueryRequest, CollectionQueryResult, CommandEnvelope, CommandResponseEnvelope,
    ErrorCategory, ErrorEnvelope, ErrorSeverity, RESOURCE_MANAGER_KNOWLEDGE_ENTRIES_LIST_OPERATION,
    RESOURCE_MANAGER_KNOWLEDGE_SEARCH_OPERATION, Retryability, TraceContext,
    XINGSHI_NODE_EXECUTION_OPERATION, XingshiKnowledgeMaterialEntryListRequest,
    XingshiKnowledgeMaterialEntryListResult, XingshiKnowledgeSearchRequest,
    XingshiKnowledgeSearchResult, XingshiNodeExecutionRequest, XingshiNodeExecutionResult,
};
use yichen_xingshi_bridge::{
    PostgresXingshiKnowledgeStore, XingshiKnowledgeError, XingshiKnowledgeErrorKind,
};

use crate::beichen::{DesktopBeichenState, XingshiNodeRuntimePort};
use crate::ipc::random_hex;

const PENDING_COMMAND: &str = "xingshi.pending_knowledge_query";
const KNOWLEDGE_COMMAND: &str = "xingshi.knowledge_base_query";

pub fn execute_node(
    runtime: &DesktopBeichenState,
    request: CommandEnvelope<XingshiNodeExecutionRequest>,
    person_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<CommandResponseEnvelope<XingshiNodeExecutionResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != XINGSHI_NODE_EXECUTION_OPERATION {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let (Some(person_id), Some(workspace_id)) = (person_id, workspace_id) else {
        return failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    };
    if request.payload.actor_id != person_id || request.payload.workspace_id != workspace_id {
        return failed(
            trace,
            request.command_id,
            "xingshi.execution_scope_mismatch",
            ErrorCategory::Authorization,
            Retryability::Never,
        );
    }
    match runtime.execute_xingshi_node(&trace, &request.payload) {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => CommandResponseEnvelope::failed(trace, request.command_id, *error)
            .map_err(|_| "desktop.response_envelope_unavailable"),
    }
}

pub fn query_pending(
    store: Option<&PostgresXingshiKnowledgeStore>,
    request: CommandEnvelope<CollectionQueryRequest>,
    workspace_id: Option<&str>,
) -> Result<CommandResponseEnvelope<CollectionQueryResult>, &'static str> {
    query(
        store,
        request,
        workspace_id,
        PENDING_COMMAND,
        |store, workspace, query| store.query_pending(workspace, query),
    )
}

pub fn query_knowledge(
    store: Option<&PostgresXingshiKnowledgeStore>,
    request: CommandEnvelope<CollectionQueryRequest>,
    workspace_id: Option<&str>,
) -> Result<CommandResponseEnvelope<CollectionQueryResult>, &'static str> {
    query(
        store,
        request,
        workspace_id,
        KNOWLEDGE_COMMAND,
        |store, workspace, query| store.query_knowledge(workspace, query),
    )
}

pub fn list_knowledge_material_entries(
    store: Option<&PostgresXingshiKnowledgeStore>,
    request: CommandEnvelope<XingshiKnowledgeMaterialEntryListRequest>,
    workspace_id: Option<&str>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeMaterialEntryListResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != RESOURCE_MANAGER_KNOWLEDGE_ENTRIES_LIST_OPERATION {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let (Some(store), Some(workspace_id)) = (store, workspace_id) else {
        return failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    };
    if request.payload.validate().is_err() {
        return failed(
            trace,
            request.command_id,
            "xingshi.query_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        );
    }
    if request.payload.workspace_id != workspace_id {
        return failed(
            trace,
            request.command_id,
            "xingshi.query_scope_mismatch",
            ErrorCategory::Authorization,
            Retryability::Never,
        );
    }
    match store.list_knowledge_material_entries(&request.payload) {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => query_failure(trace, request.command_id, error),
    }
}

pub fn search_knowledge_material_entries(
    store: Option<&PostgresXingshiKnowledgeStore>,
    request: CommandEnvelope<XingshiKnowledgeSearchRequest>,
    workspace_id: Option<&str>,
) -> Result<CommandResponseEnvelope<XingshiKnowledgeSearchResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != RESOURCE_MANAGER_KNOWLEDGE_SEARCH_OPERATION {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let (Some(store), Some(workspace_id)) = (store, workspace_id) else {
        return failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    };
    if request.payload.validate().is_err() {
        return failed(
            trace,
            request.command_id,
            "xingshi.query_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        );
    }
    if request.payload.workspace_id != workspace_id {
        return failed(
            trace,
            request.command_id,
            "xingshi.query_scope_mismatch",
            ErrorCategory::Authorization,
            Retryability::Never,
        );
    }
    match store.search_knowledge_entries(&request.payload) {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => query_failure(trace, request.command_id, error),
    }
}

fn query(
    store: Option<&PostgresXingshiKnowledgeStore>,
    request: CommandEnvelope<CollectionQueryRequest>,
    workspace_id: Option<&str>,
    command: &str,
    run: impl FnOnce(
        &PostgresXingshiKnowledgeStore,
        &str,
        &CollectionQueryRequest,
    ) -> Result<CollectionQueryResult, XingshiKnowledgeError>,
) -> Result<CommandResponseEnvelope<CollectionQueryResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let (Some(store), Some(workspace_id)) = (store, workspace_id) else {
        return failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    };
    match run(store, workspace_id, &request.payload) {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => query_failure(trace, request.command_id, error),
    }
}

fn query_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: XingshiKnowledgeError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (code, category, retryability) = match error.kind() {
        XingshiKnowledgeErrorKind::InvalidInput => (
            "xingshi.query_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        XingshiKnowledgeErrorKind::QueryTooBroad => (
            "xingshi.query_too_broad",
            ErrorCategory::RateLimited,
            Retryability::Manual,
        ),
        XingshiKnowledgeErrorKind::StorageUnavailable => (
            "xingshi.query_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Manual,
        ),
        _ => (
            "xingshi.query_conflict",
            ErrorCategory::Conflict,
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
