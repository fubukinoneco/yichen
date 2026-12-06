use serde_json::Value;
use yichen_contracts::{LocalFileAvailability, LocalFileDirectoryTargetsPage, LocalFileDirectoryTargetsRequest,
    LocalFileEntryKind, LocalFileEntryView, LocalFileListPage, LocalFileListRequest, LocalFilePublishedEntriesPage,
    LocalFilePublishedEntriesRequest, RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, RemoteRequestEffect,
    RemoteRequestEnvelope, RemoteRequestScope, TraceContext, WorkspaceRemoteResourceRequest, WorkspaceRemoteResourceResult,
    LOCAL_FILE_REMOTE_PAGE_MAX, REMOTE_PROTOCOL_CURRENT_VERSION, WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION};
use yichen_interconnect::client::{LOCAL_FILES_METADATA_CAPABILITY, random_hex};

use super::{LocalFilesRead, LocalFilesResult};

pub(super) const CONTENT_ID: &str = "server.local_files";

impl LocalFilesRead {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        let invalid = |_| "local_files.invalid_request";
        let size = match self {
            Self::PublishedEntries { request } => { request.validate().map_err(invalid)?; Some(request.page_size) },
            Self::DirectoryTargets { request } => { request.validate().map_err(invalid)?; Some(request.page_size) },
            Self::EnterPublishedEntry { request } => { request.selector.validate().map_err(invalid)?; None },
            Self::List { request } => { request.validate().map_err(invalid)?; Some(request.page_size) },
        };
        if size.is_some_and(|size| size > LOCAL_FILE_REMOTE_PAGE_MAX) { return Err("local_files.limit_exceeded"); }
        Ok(())
    }

    pub(super) fn operation(&self) -> &'static str {
        match self {
            Self::PublishedEntries { .. } => "local_files.published_entries",
            Self::DirectoryTargets { .. } => "local_files.directory_targets",
            Self::EnterPublishedEntry { .. } => "local_files.enter_published_entry",
            Self::List { .. } => "local_files.list",
        }
    }

    pub(super) fn request(&self, workspace_id: &str, session: &RemoteAuthenticatedSession, now: u64)
        -> Result<RemoteRequestEnvelope<Value>, &'static str> {
        self.validate()?;
        session.validate().map_err(|_| "remote.session_invalid")?;
        if session.kind != RemoteAuthenticatedSessionKind::ServerMember || session.workspace_id != workspace_id {
            return Err("remote.request_context_changed");
        }
        if ["workspace.read", LOCAL_FILES_METADATA_CAPABILITY].into_iter()
            .any(|required| !session.granted_capabilities.iter().any(|capability| capability == required)) {
            return Err("remote.capability_forbidden");
        }
        let arguments = match self {
            Self::PublishedEntries { request } => serde_json::to_value(request),
            Self::DirectoryTargets { request } => serde_json::to_value(request),
            Self::EnterPublishedEntry { request } => serde_json::to_value(request),
            Self::List { request } => serde_json::to_value(request),
        }.map_err(|_| "local_files.invalid_request")?;
        let resource = WorkspaceRemoteResourceRequest { workspace_id: workspace_id.into(), content_id: CONTENT_ID.into(),
            operation: self.operation().into(), effect: RemoteRequestEffect::ReadOnly, idempotency_key: None, arguments };
        resource.validate().map_err(|_| "local_files.invalid_request")?;
        let request = RemoteRequestEnvelope { protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?).map_err(|_| "remote.trace_unavailable")?,
            request_id: random_hex::<16>()?, workspace_id: workspace_id.into(),
            scope: RemoteRequestScope::Session { session_id: session.session_id.clone() },
            operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.into(), effect: RemoteRequestEffect::ReadOnly,
            client_time_unix_ms: now, payload: serde_json::to_value(resource).map_err(|_| "local_files.invalid_request")?, idempotency: None };
        request.validate().map_err(|_| "local_files.invalid_request")?;
        request.validate_wire_size().map_err(|_| "remote.request_too_large")?;
        Ok(request)
    }

    pub(super) fn result(&self, data: Value) -> Result<LocalFilesResult, &'static str> {
        let invalid = |_| "remote.resource_response_invalid";
        let body: WorkspaceRemoteResourceResult = serde_json::from_value(data).map_err(invalid)?;
        body.validate().map_err(|_| "remote.resource_response_invalid")?;
        if body.content_id != CONTENT_ID || body.operation != self.operation() {
            return Err("remote.resource_response_binding_invalid");
        }
        match self {
            Self::PublishedEntries { request } => {
                let page: LocalFilePublishedEntriesPage = serde_json::from_value(body.data).map_err(invalid)?;
                if page.entries.len() > usize::from(request.page_size)
                    || page.next_after.is_some() && page.next_after == request.after {
                    return Err("remote.resource_response_binding_invalid");
                }
                LocalFilePublishedEntriesRequest { after: page.next_after.clone(), page_size: request.page_size }
                    .validate().map_err(|_| "remote.resource_response_invalid")?;
                for entry in &page.entries {
                    entry.selector.validate().map_err(|_| "remote.resource_response_invalid")?;
                    if entry.availability != LocalFileAvailability::Unchecked { return Err("remote.resource_response_binding_invalid"); }
                }
                Ok(LocalFilesResult::PublishedEntries { page })
            }
            Self::DirectoryTargets { request } => {
                let page: LocalFileDirectoryTargetsPage = serde_json::from_value(body.data).map_err(invalid)?;
                if page.targets.len() > usize::from(request.page_size)
                    || page.next_after.is_some() && page.next_after == request.after {
                    return Err("remote.resource_response_binding_invalid");
                }
                LocalFileDirectoryTargetsRequest { after: page.next_after.clone(), page_size: request.page_size }
                    .validate().map_err(|_| "remote.resource_response_invalid")?;
                Ok(LocalFilesResult::DirectoryTargets { page })
            }
            Self::EnterPublishedEntry { .. } => {
                let entry: LocalFileEntryView = serde_json::from_value(body.data).map_err(invalid)?;
                if entry.kind != LocalFileEntryKind::Directory || entry.byte_length.is_some() { return Err("remote.resource_response_binding_invalid"); }
                Ok(LocalFilesResult::EnterPublishedEntry { entry })
            }
            Self::List { request } => {
                let page: LocalFileListPage = serde_json::from_value(body.data).map_err(invalid)?;
                if page.directory_ref != request.directory_ref || page.entries.len() > usize::from(request.page_size)
                    || page.next_cursor.is_some() && page.next_cursor == request.cursor {
                    return Err("remote.resource_response_binding_invalid");
                }
                LocalFileListRequest { directory_ref: page.directory_ref.clone(), cursor: page.next_cursor.clone(), page_size: request.page_size }
                    .validate().map_err(|_| "remote.resource_response_invalid")?;
                Ok(LocalFilesResult::List { page })
            }
        }
    }
}
