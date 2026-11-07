//! Host-local file service entry, captured independently of canonical transfers.
//! Available means installed routes, not a published directory or ready worker.

use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, IdempotencyResultOrigin, LOCAL_FILE_REMOTE_PAGE_MAX,
    LocalFileAvailability,
    LocalFileDirectoryTargetsPage, LocalFileDirectoryTargetsRequest,
    LocalFileEnterPublishedEntryRequest, LocalFileEntryKind, LocalFileEntryView, LocalFileListPage,
    LocalFileListRequest, LocalFilePublishedEntriesPage, LocalFilePublishedEntriesRequest,
    LocalFileRootKind, LocalFileRootView, LocalFileViewDirectory, LocalFileViewLease,
    LocalFileShortcutView, LocalFileShortcutSaveRequest, LOCAL_FILE_SHORTCUT_LIMIT,
    RemoteAuthenticatedSession, RemoteRequestEffect, RemoteRequestEnvelope, RemoteWireResponse,
    Retryability, ServerFileAction, ServerLicense, ServerSessionEstablished,
    WORKSPACE_PAGE_MAX_FIXED_MODULES, WorkspaceEntryKind, WorkspaceFixedModuleDeclaration,
    WorkspaceFixedModuleKind, WorkspaceModuleServiceMode, WorkspacePageAvailability,
    WorkspacePageDeclaration, WorkspaceRemoteResourceRequest, WorkspaceRemoteResourceResult,
};
use yichen_server::ServerWorkspacePageRequest;

use super::{ServerHostContext, map_session_error_or, map_workspace_page_error_or};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::local_file_runtime::{
    CapturedLocalFileDomain, DesktopLocalFilesState, captured_owner_domain,
};
use crate::postgres::DesktopPostgresState;

#[path = "interconnect_file_projection/mutation.rs"]
mod mutation;
#[path = "interconnect_file_projection/shortcuts.rs"]
mod shortcuts;

pub(super) const CONTENT_ID: &str = "server.local_files";
pub(super) const METADATA_CAPABILITY: &str =
    yichen_contracts::WORKSPACE_LOCAL_FILES_METADATA_CAPABILITY;
pub(super) const PUBLISHED_ENTRIES: &str = "local_files.published_entries";
pub(super) const DIRECTORY_TARGETS: &str = "local_files.directory_targets";
pub(super) const ENTER_PUBLISHED_ENTRY: &str = "local_files.enter_published_entry";
pub(super) const LIST: &str = "local_files.list";
pub(super) const VIEW_OPEN: &str = "local_files.view.open";
pub(super) const VIEW_HOME: &str = "local_files.view.home";
pub(super) const WINDOW_CLOSE: &str = "local_files.window.close";
pub(super) const SHORTCUTS_LIST: &str = "local_files.shortcuts.list";
pub(super) const SHORTCUTS_OPEN: &str = "local_files.shortcuts.open";
pub(super) const SHORTCUTS_LOOKUP: &str = "local_files.shortcuts.lookup";
pub(super) const VIEW_REPLACE: &str = "local_files.view.replace";
pub(super) const VIEW_CLOSE: &str = "local_files.view.close";
pub(super) const VIEW_REFRESH: &str = "local_files.view.refresh";
pub(super) const VIEW_NAVIGATE: &str = "local_files.view.navigate";
pub(super) const VIEW_PARENT: &str = "local_files.view.parent";
pub(super) const VIEW_FORK: &str = "local_files.view.fork";

pub(super) struct CapturedHostFileSource {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    server_root: PathBuf,
    license: ServerLicense,
    facade_installed: bool,
    #[cfg(test)]
    domain_calls: AtomicU64,
    #[cfg(test)]
    catalog_calls: AtomicU64,
}

impl CapturedHostFileSource {
    pub(super) fn capture(app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        license: &ServerLicense) -> Result<Self, &'static str> {
        let source = Self {
            app: app.clone(),
            scope: scope.clone(),
            server_root: app.state::<DesktopPostgresState>().primary_server_root(),
            license: license.clone(),
            facade_installed: app.try_state::<DesktopLocalFilesState>().is_some(),
            #[cfg(test)]
            domain_calls: AtomicU64::new(0),
            #[cfg(test)]
            catalog_calls: AtomicU64::new(0),
        };
        source.check_current_source()?;
        Ok(source)
    }

    pub(super) fn checked_scope(&self) -> Result<&AuthenticatedInterconnectScope, &'static str> {
        self.check_current_source()?;
        Ok(&self.scope)
    }

    fn check_current_source(&self) -> Result<(), &'static str> {
        let identity = self.app.state::<DesktopIdentityState>();
        crate::server_authorization_commands::check_local_scope(&identity, &self.scope)?;
        let postgres = self.app.state::<DesktopPostgresState>();
        if postgres.primary_server_root() != self.server_root
            || postgres.primary_server_public_license()? != self.license
        {
            return Err("remote.request_context_changed");
        }
        crate::server_authorization_commands::check_local_scope(&identity, &self.scope)
    }

    fn availability(&self) -> Result<WorkspacePageAvailability, &'static str> {
        service_availability(|| self.check_current_source(), self.facade_installed)
    }

    pub(super) fn for_session(
        &self,
        session: &ServerSessionEstablished,
    ) -> Result<CapturedLocalFileDomain, &'static str> {
        session
            .validate()
            .map_err(|_| "remote.resource_binding_invalid")?;
        self.check_current_source()?;
        if session.workspace_id != self.license.claims.workspace_id
            || session.server_id != self.license.claims.server_id
        {
            return Err("remote.resource_binding_invalid");
        }
        if !self.facade_installed {
            return Err("local_files.unavailable");
        }
        #[cfg(test)]
        self.domain_calls.fetch_add(1, Ordering::Relaxed);
        let result = captured_owner_domain(&self.app, &self.scope).and_then(|domain| {
            domain.for_authenticated_server_session(session, connection_epoch(&self.scope))
        });
        self.check_current_source()?;
        result.map_err(crate::local_file_commands::error_code)
    }

    pub(super) fn observe_display_activity(&self, session: &ServerSessionEstablished, now: u64) -> Result<(), &'static str> {
        self.check_current_source()?;
        session.validate().map_err(|_| "remote.resource_binding_invalid")?;
        if session.workspace_id != self.license.claims.workspace_id || session.server_id != self.license.claims.server_id {
            return Err("remote.resource_binding_invalid");
        }
        let Some(domain) = self.app.state::<DesktopLocalFilesState>().existing_for_scope(&self.app, &self.scope)
            .map_err(crate::local_file_commands::error_code)? else { return Ok(()); };
        // respond has just committed this exact authenticated device activity.
        // Do not create a file owner, attach a source, or probe a directory.
        let actor = yichen_local_files::TrustedFileActor::ServerMember {
            workspace_id: session.workspace_id.clone(), session_id: session.session_id.clone(), member_id: session.member_id.clone(),
            device_id: session.device_id.clone(), connection_epoch: connection_epoch(&self.scope),
        };
        domain.manager.observe_file_display(&actor, now).map_err(crate::local_file_commands::error_code)?;
        self.check_current_source()
    }

    #[cfg(test)]
    pub(super) fn fixture_call_counts(&self) -> (u64, u64) {
        (
            self.domain_calls.load(Ordering::Acquire),
            self.catalog_calls.load(Ordering::Acquire),
        )
    }

    fn invoke(
        &self,
        session: &ServerSessionEstablished,
        request: &ReadRequest,
    ) -> Result<Value, &'static str> {
        let domain = self.for_session(session)?;
        domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        #[cfg(test)]
        if matches!(
            &request.action,
            ReadAction::PublishedEntries(_) | ReadAction::DirectoryTargets(_)
        ) {
            self.catalog_calls.fetch_add(1, Ordering::Relaxed);
        }
        // RAM ref/cursor TTL starts after cold construction and current session qualification.
        let now = crate::ipc::unix_time_ms()?;
        if !matches!(&request.action, ReadAction::ViewHome | ReadAction::ShortcutLookup(_)) && let Some(view) = &request.view {
            domain.manager.validate_browse_view(&domain.actor, view, now).map_err(crate::local_file_commands::error_code)?;
        }
        let result = match &request.action {
            ReadAction::PublishedEntries(request) => domain
                .manager
                .published_entries(&domain.actor, request)
                .map(serde_json::to_value),
            ReadAction::DirectoryTargets(request) => domain
                .manager
                .published_directory_targets(&domain.actor, request)
                .map(serde_json::to_value),
            ReadAction::EnterPublishedEntry(input) => match &request.view {
                Some(view) => domain.manager.enter_published_entry_in_browse_view(&domain.actor, &input.selector, view, now),
                None => domain.manager.enter_published_entry(&domain.actor, &input.selector, now),
            }.map(serde_json::to_value),
            ReadAction::List(input) => match &request.view {
                Some(view) => domain.manager.list_in_browse_view(&domain.actor, input, view, now),
                None => domain.manager.list(&domain.actor, input, now),
            }.map(serde_json::to_value),
            ReadAction::ViewOpen(key) => domain.manager.open_file_window(&domain.actor, key.as_deref(), now).map(serde_json::to_value),
            ReadAction::ViewHome => domain.manager.home_file_window(&domain.actor, request.required_view()?, now).map(serde_json::to_value),
            ReadAction::WindowClose(key) => domain.manager.close_file_window(&domain.actor, key, now)
                .map(|_| Ok(serde_json::json!({ "closed": true }))),
            ReadAction::ShortcutsList => domain.manager.file_shortcuts(&domain.actor).map(serde_json::to_value),
            ReadAction::ShortcutOpen(id) => domain.manager.open_file_shortcut(&domain.actor, request.required_view()?, id, now).map(serde_json::to_value),
            ReadAction::ShortcutLookup(input) => domain.manager.lookup_saved_file_shortcut(&domain.actor,
                request.required_view()?, input).map(serde_json::to_value),
            ReadAction::ViewReplace => domain.manager.replace_browse_page(&domain.actor, request.required_view()?, now).map(serde_json::to_value),
            ReadAction::ViewClose => domain.manager.close_browse_view(&domain.actor, request.required_view()?, now)
                .map(|_| Ok(serde_json::json!({ "closed": true }))),
            ReadAction::ViewRefresh => domain.manager.refresh_browse_directory(&domain.actor, request.required_view()?, now).map(serde_json::to_value),
            ReadAction::ViewNavigate(directory) => domain.manager.navigate_browse_directory(&domain.actor, request.required_view()?, directory, now)
                .map(serde_json::to_value),
            ReadAction::ViewParent => domain.manager.parent_browse_directory(&domain.actor, request.required_view()?, now).map(serde_json::to_value),
            ReadAction::ViewFork => domain.manager.fork_browse_directory(&domain.actor, request.required_view()?, now).map(serde_json::to_value),
        };
        if matches!(&request.action, ReadAction::PublishedEntries(_) | ReadAction::DirectoryTargets(_)
            | ReadAction::EnterPublishedEntry(_) | ReadAction::List(_))
            && let Some(view) = &request.view {
            domain.manager.validate_browse_view(&domain.actor, view, crate::ipc::unix_time_ms()?)
                .map_err(crate::local_file_commands::error_code)?;
        }
        // A service declaration never replaces the domain's current A1/source checks.
        self.check_current_source()?;
        domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        let data = result
            .map_err(crate::local_file_commands::error_code)?
            .map_err(|_| "remote.resource_response_invalid")?;
        if request.include_receipt_scope {
            let view = serde_json::from_value(data).map_err(|_| "remote.resource_response_invalid")?;
            serde_json::to_value(mutation::ScopedViewLease {
                view,
                receipt_scope: mutation::receipt_scope(&self.license, &session.workspace_id,
                    &session.server_id, &session.member_id, &session.device_id)?,
            }).map_err(|_| "remote.resource_response_invalid")
        } else {
            Ok(data)
        }
    }
}

struct ReadRequest { action: ReadAction, view: Option<LocalFileViewLease>, include_receipt_scope: bool }
enum ReadAction {
    PublishedEntries(LocalFilePublishedEntriesRequest),
    DirectoryTargets(LocalFileDirectoryTargetsRequest),
    EnterPublishedEntry(LocalFileEnterPublishedEntryRequest),
    List(LocalFileListRequest),
    ViewOpen(Option<String>),
    ViewHome,
    WindowClose(String),
    ShortcutsList,
    ShortcutOpen(String),
    ShortcutLookup(LocalFileShortcutSaveRequest),
    ViewReplace,
    ViewFork,
    ViewClose,
    ViewRefresh,
    ViewNavigate(String),
    ViewParent,
}

impl ReadRequest {
    fn required_view(&self) -> Result<&LocalFileViewLease, &'static str> {
        self.view.as_ref().ok_or("remote.resource_request_invalid")
    }
    fn parse(resource: &WorkspaceRemoteResourceRequest) -> Result<Self, &'static str> {
        resource
            .validate()
            .map_err(|_| "remote.resource_request_invalid")?;
        if resource.content_id != CONTENT_ID || resource.effect != RemoteRequestEffect::ReadOnly {
            return Err("remote.resource_binding_invalid");
        }
        let mut resource = resource.clone();
        let arguments = resource.arguments.as_object_mut().ok_or("remote.resource_request_invalid")?;
        let include_receipt_scope = match arguments.remove("include_receipt_scope") {
            None => false,
            Some(Value::Bool(true)) if resource.operation == VIEW_OPEN => true,
            Some(_) => return Err("remote.resource_request_invalid"),
        };
        let view: Option<LocalFileViewLease> = arguments.remove("view").filter(|value| !value.is_null())
            .map(serde_json::from_value).transpose().map_err(|_| "remote.resource_request_invalid")?;
        if let Some(view) = &view { view.validate().map_err(|_| "remote.resource_request_invalid")?; }
        let action = ReadAction::parse(&resource)?;
        match &action {
            ReadAction::ViewOpen(_) | ReadAction::WindowClose(_) | ReadAction::ShortcutsList if view.is_some() => return Err("remote.resource_request_invalid"),
            ReadAction::ViewHome | ReadAction::ShortcutOpen(_) | ReadAction::ShortcutLookup(_) | ReadAction::ViewReplace | ReadAction::ViewFork | ReadAction::ViewClose | ReadAction::ViewRefresh | ReadAction::ViewNavigate(_) | ReadAction::ViewParent if view.is_none() =>
                return Err("remote.resource_request_invalid"),
            _ => {},
        }
        Ok(Self { action, view, include_receipt_scope })
    }

    fn check_result(&self, data: &Value) -> Result<(), &'static str> {
        if self.include_receipt_scope {
            let scoped: mutation::ScopedViewLease = serde_json::from_value(data.clone())
                .map_err(|_| "remote.resource_response_invalid")?;
            return scoped.validate();
        }
        self.action.check_result(data)?;
        if matches!(&self.action, ReadAction::ViewHome | ReadAction::ShortcutOpen(_) | ReadAction::ViewReplace | ReadAction::ViewFork | ReadAction::ViewRefresh | ReadAction::ViewNavigate(_) | ReadAction::ViewParent) {
            let actual: LocalFileViewLease = match &self.action {
                ReadAction::ViewHome | ReadAction::ViewReplace => serde_json::from_value(data.clone()),
                _ => serde_json::from_value::<LocalFileViewDirectory>(data.clone()).map(|value| value.view),
            }.map_err(|_| "remote.resource_response_invalid")?;
            let old = self.required_view()?;
            if matches!(&self.action, ReadAction::ViewFork) {
                if actual.view_ref == old.view_ref || actual.page_generation != 1 {
                    return Err("remote.resource_response_binding_invalid");
                }
                return Ok(());
            }
            let generation_matches = if matches!(&self.action, ReadAction::ViewHome) { actual.page_generation > old.page_generation }
                else { old.page_generation.checked_add(1) == Some(actual.page_generation) };
            if actual.view_ref != old.view_ref || !generation_matches {
                return Err("remote.resource_response_binding_invalid");
            }
        }
        Ok(())
    }
}

impl ReadAction {
    fn parse(resource: &WorkspaceRemoteResourceRequest) -> Result<Self, &'static str> {
        let invalid = |_| "remote.resource_request_invalid";
        match resource.operation.as_str() {
            PUBLISHED_ENTRIES => {
                let request: LocalFilePublishedEntriesRequest =
                    serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                request
                    .validate()
                    .map_err(|_| "remote.resource_request_invalid")?;
                if request.page_size > LOCAL_FILE_REMOTE_PAGE_MAX {
                    return Err("local_files.limit_exceeded");
                }
                Ok(Self::PublishedEntries(request))
            }
            DIRECTORY_TARGETS => {
                let request: LocalFileDirectoryTargetsRequest =
                    serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                request
                    .validate()
                    .map_err(|_| "remote.resource_request_invalid")?;
                if request.page_size > LOCAL_FILE_REMOTE_PAGE_MAX {
                    return Err("local_files.limit_exceeded");
                }
                Ok(Self::DirectoryTargets(request))
            }
            ENTER_PUBLISHED_ENTRY => {
                let request: LocalFileEnterPublishedEntryRequest =
                    serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                request
                    .selector
                    .validate()
                    .map_err(|_| "remote.resource_request_invalid")?;
                Ok(Self::EnterPublishedEntry(request))
            }
            LIST => {
                let request: LocalFileListRequest =
                    serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                request
                    .validate()
                    .map_err(|_| "remote.resource_request_invalid")?;
                if request.page_size > LOCAL_FILE_REMOTE_PAGE_MAX {
                    return Err("local_files.limit_exceeded");
                }
                Ok(Self::List(request))
            }
            VIEW_OPEN => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Open { #[serde(default)] window_key: Option<String> }
                let input: Open = serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                if let Some(key) = &input.window_key { check_window_key(key)?; }
                Ok(Self::ViewOpen(input.window_key))
            }
            WINDOW_CLOSE => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Close { window_key: String }
                let input: Close = serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                check_window_key(&input.window_key)?;
                Ok(Self::WindowClose(input.window_key))
            }
            SHORTCUTS_OPEN => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Open { shortcut_id: String }
                let input: Open = serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                yichen_contracts::LocalFileShortcutDeleteRequest { operation_id: "validate".into(), shortcut_id: input.shortcut_id.clone() }
                    .validate().map_err(|_| "remote.resource_request_invalid")?;
                Ok(Self::ShortcutOpen(input.shortcut_id))
            }
            SHORTCUTS_LOOKUP => {
                let input: LocalFileShortcutSaveRequest = serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                input.validate().map_err(|_| "remote.resource_request_invalid")?;
                Ok(Self::ShortcutLookup(input))
            }
            VIEW_HOME | SHORTCUTS_LIST | VIEW_REPLACE | VIEW_FORK | VIEW_CLOSE | VIEW_REFRESH | VIEW_PARENT => {
                if resource.arguments.as_object().is_none_or(|arguments| !arguments.is_empty()) {
                    return Err("remote.resource_request_invalid");
                }
                Ok(match resource.operation.as_str() {
                    VIEW_HOME => Self::ViewHome, SHORTCUTS_LIST => Self::ShortcutsList, VIEW_REPLACE => Self::ViewReplace,
                    VIEW_CLOSE => Self::ViewClose, VIEW_REFRESH => Self::ViewRefresh, VIEW_FORK => Self::ViewFork, _ => Self::ViewParent,
                })
            }
            VIEW_NAVIGATE => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Navigate { directory_ref: String }
                let input: Navigate = serde_json::from_value(resource.arguments.clone()).map_err(invalid)?;
                LocalFileListRequest { directory_ref: input.directory_ref.clone(), cursor: None, page_size: 1 }
                    .validate().map_err(|_| "remote.resource_request_invalid")?;
                Ok(Self::ViewNavigate(input.directory_ref))
            }
            _ => Err("remote.unsupported_operation"),
        }
    }

    fn check_result(&self, data: &Value) -> Result<(), &'static str> {
        let invalid = |_| "remote.resource_response_invalid";
        match self {
            Self::PublishedEntries(request) => {
                let page: LocalFilePublishedEntriesPage =
                    serde_json::from_value(data.clone()).map_err(invalid)?;
                if page.entries.len() > usize::from(request.page_size) {
                    return Err("remote.resource_response_binding_invalid");
                }
                LocalFilePublishedEntriesRequest {
                    after: page.next_after,
                    page_size: request.page_size,
                }
                .validate()
                .map_err(|_| "remote.resource_response_invalid")?;
                for entry in page.entries {
                    entry
                        .selector
                        .validate()
                        .map_err(|_| "remote.resource_response_invalid")?;
                    if entry.availability != LocalFileAvailability::Unchecked {
                        return Err("remote.resource_response_binding_invalid");
                    }
                }
            }
            Self::DirectoryTargets(request) => {
                let page: LocalFileDirectoryTargetsPage =
                    serde_json::from_value(data.clone()).map_err(invalid)?;
                if page.targets.len() > usize::from(request.page_size) {
                    return Err("remote.resource_response_binding_invalid");
                }
                LocalFileDirectoryTargetsRequest {
                    after: page.next_after,
                    page_size: request.page_size,
                }
                .validate()
                .map_err(|_| "remote.resource_response_invalid")?;
            }
            Self::EnterPublishedEntry(_) => {
                let entry: LocalFileEntryView =
                    serde_json::from_value(data.clone()).map_err(invalid)?;
                if entry.kind != LocalFileEntryKind::Directory || entry.byte_length.is_some() {
                    return Err("remote.resource_response_binding_invalid");
                }
                check_remote_mutation_support(&entry)?;
            }
            Self::List(request) => {
                let page: LocalFileListPage =
                    serde_json::from_value(data.clone()).map_err(invalid)?;
                if page.directory_ref != request.directory_ref
                    || page.entries.len() > usize::from(request.page_size)
                {
                    return Err("remote.resource_response_binding_invalid");
                }
                check_remote_resolved_root(page.resolved_root.as_ref(), &page.directory_ref)?;
                for entry in &page.entries {
                    check_remote_mutation_support(entry)?;
                    check_remote_root_mutation_support(page.resolved_root.as_ref(), entry)?;
                }
                LocalFileListRequest {
                    directory_ref: page.directory_ref,
                    cursor: page.next_cursor,
                    page_size: request.page_size,
                }
                .validate()
                .map_err(|_| "remote.resource_response_invalid")?;
            }
            Self::ViewOpen(_) | Self::ViewHome | Self::ViewReplace => {
                let view: LocalFileViewLease = serde_json::from_value(data.clone()).map_err(invalid)?;
                view.validate().map_err(|_| "remote.resource_response_invalid")?;
            }
            Self::ViewClose | Self::WindowClose(_) => {
                if data != &serde_json::json!({ "closed": true }) { return Err("remote.resource_response_invalid"); }
            }
            Self::ShortcutsList => {
                let views: Vec<LocalFileShortcutView> = serde_json::from_value(data.clone()).map_err(invalid)?;
                if views.len() > LOCAL_FILE_SHORTCUT_LIMIT { return Err("remote.resource_response_invalid"); }
                for view in views { shortcuts::check_view(&view)?; }
            }
            Self::ShortcutLookup(_) => {
                let view: Option<LocalFileShortcutView> = serde_json::from_value(data.clone()).map_err(invalid)?;
                if let Some(view) = view { shortcuts::check_view(&view)?; }
            }
            Self::ShortcutOpen(_) | Self::ViewRefresh | Self::ViewNavigate(_) | Self::ViewParent | Self::ViewFork => {
                let directory: LocalFileViewDirectory = serde_json::from_value(data.clone()).map_err(invalid)?;
                directory.view.validate().map_err(|_| "remote.resource_response_invalid")?;
                if directory.directory.kind != LocalFileEntryKind::Directory || directory.directory.byte_length.is_some() {
                    return Err("remote.resource_response_binding_invalid");
                }
                check_remote_mutation_support(&directory.directory)?;
                check_remote_resolved_root(directory.resolved_root.as_ref(), &directory.directory.entry_ref)?;
                check_remote_root_mutation_support(directory.resolved_root.as_ref(), &directory.directory)?;
            }
        }
        Ok(())
    }
}

fn check_window_key(key: &str) -> Result<(), &'static str> {
    if key.is_empty() || key.len() > 192 || !key.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c)) {
        return Err("remote.resource_request_invalid");
    }
    Ok(())
}

fn check_remote_mutation_support(entry: &LocalFileEntryView) -> Result<(), &'static str> {
    if entry.display_selector.is_some() { return Err("remote.resource_response_invalid"); }
    let Some(actions) = &entry.mutation_actions else { return Ok(()); };
    for (index, action) in actions.iter().enumerate() {
        if !matches!(action, ServerFileAction::CreateFile | ServerFileAction::Mkdir | ServerFileAction::Delete | ServerFileAction::MoveRename)
            || actions[..index].contains(action) {
            return Err("remote.resource_response_invalid");
        }
        if entry.kind == LocalFileEntryKind::File && matches!(action, ServerFileAction::CreateFile | ServerFileAction::Mkdir) {
            return Err("remote.resource_response_binding_invalid");
        }
    }
    Ok(())
}

fn check_remote_resolved_root(root: Option<&LocalFileRootView>, directory_ref: &str) -> Result<(), &'static str> {
    let Some(root) = root else { return Ok(()); };
    if root.availability != LocalFileAvailability::Available || root.security_generation == 0
        || !matches!(root.kind, LocalFileRootKind::LocalVolume | LocalFileRootKind::ConnectedNetwork)
        || root.entry_ref.as_deref().is_some_and(|reference| reference != directory_ref) {
        return Err("remote.resource_response_binding_invalid");
    }
    Ok(())
}

fn check_remote_root_mutation_support(root: Option<&LocalFileRootView>, entry: &LocalFileEntryView) -> Result<(), &'static str> {
    let Some(root) = root else { return Ok(()); };
    if entry.mutation_actions.as_ref().is_some_and(|actions|
        (root.kind == LocalFileRootKind::ConnectedNetwork && !actions.is_empty())
            || (root.entry_ref.as_deref() == Some(entry.entry_ref.as_str())
                && actions.iter().any(|action| matches!(action, ServerFileAction::Delete | ServerFileAction::MoveRename)))) {
        return Err("remote.resource_response_binding_invalid");
    }
    Ok(())
}

pub(super) fn required_capability(
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<&'static str, &'static str> {
    Ok(resource_policy(resource)?.0)
}

pub(super) fn resource_policy(
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<(&'static str, RemoteRequestEffect), &'static str> {
    if mutation::is_operation(&resource.operation) {
        return mutation::policy(resource);
    }
    if shortcuts::is_write(&resource.operation) { return shortcuts::policy(resource); }
    ReadRequest::parse(resource)?;
    Ok(("workspace.read", RemoteRequestEffect::ReadOnly))
}

pub(super) fn uses_bound_receipt_response(resource: &WorkspaceRemoteResourceRequest) -> bool {
    resource.content_id == CONTENT_ID && (mutation::is_operation(&resource.operation)
        || (resource.operation == VIEW_OPEN && resource.arguments.get("include_receipt_scope") == Some(&Value::Bool(true))))
}

pub(super) fn authenticated_receipt_scope(
    resource: &WorkspaceRemoteResourceRequest,
    session: &RemoteAuthenticatedSession,
    license: &ServerLicense,
) -> Result<String, &'static str> {
    mutation::authenticated_receipt_scope(resource, session, license)
}

pub(super) fn check_authenticated_scope_result(
    resource: &WorkspaceRemoteResourceRequest,
    result: &WorkspaceRemoteResourceResult,
    expected_scope: &str,
) -> Result<(), &'static str> {
    if resource.operation == VIEW_OPEN && uses_bound_receipt_response(resource) {
        mutation::check_scoped_view_result(result, expected_scope)?;
    }
    Ok(())
}

pub(super) fn bound_receipt_response(
    request: &RemoteRequestEnvelope<Value>,
    response: RemoteWireResponse,
) -> Result<Result<Value, ErrorEnvelope>, &'static str> {
    mutation::bound_response(request, response)
}

pub(super) fn supports_metadata(capabilities: &[String]) -> bool {
    ["workspace.read", METADATA_CAPABILITY]
        .into_iter()
        .all(|required| {
            capabilities
                .binary_search_by(|candidate| candidate.as_str().cmp(required))
                .is_ok()
        })
}

pub(super) fn installed_metadata(
    context: &ServerHostContext,
    session: &ServerSessionEstablished,
    now: u64,
) -> Result<bool, &'static str> {
    ["workspace.read", METADATA_CAPABILITY]
        .into_iter()
        .try_fold(true, |supported, capability| {
            context
                .session_store
                .session_has_capability(&session.session_id, capability, now)
                .map(|installed| supported && installed)
        })
        .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))
}

pub(super) fn negotiate_metadata(
    page: &WorkspacePageDeclaration,
    requested: &[String],
    granted: &mut Vec<String>,
) {
    if supports_metadata(requested)
        && granted
            .binary_search_by(|candidate| candidate.as_str().cmp("workspace.read"))
            .is_ok()
        && page.fixed_modules.iter().any(|module| {
            module.module_id == CONTENT_ID
                && module.kind == WorkspaceFixedModuleKind::LocalFiles
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
        })
    {
        granted.push(METADATA_CAPABILITY.to_owned());
        granted.sort();
        granted.dedup();
    }
}

pub(super) fn filter_for_negotiated_session(
    page: &mut WorkspacePageDeclaration,
    granted: &[String],
) {
    if !supports_metadata(granted) {
        remove_declaration(page);
    }
}

pub(super) fn invoke(
    context: &ServerHostContext,
    session: &ServerSessionEstablished,
    page: &WorkspacePageDeclaration,
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    if mutation::is_operation(&resource.operation) {
        return mutation::invoke(context, session, page, resource);
    }
    if shortcuts::is_write(&resource.operation) { return shortcuts::invoke(context, session, page, resource); }
    let request = ReadRequest::parse(resource)?;
    require_service(page, &session.workspace_id, &resource.workspace_id)?;
    let source = context
        .file_source
        .as_ref()
        .ok_or("local_files.unavailable")?;
    let data = source.invoke(session, &request)?;
    let result = WorkspaceRemoteResourceResult {
        content_id: resource.content_id.clone(),
        operation: resource.operation.clone(),
        data,
    };
    // A provider's exceptional existing name fails explicitly; never trim a cursor page.
    result
        .validate()
        .map_err(|_| "local_files.limit_exceeded")?;
    request.check_result(&result.data)?;
    Ok((result.data, None))
}

pub(super) fn check_result(
    resource: &WorkspaceRemoteResourceRequest,
    result: &WorkspaceRemoteResourceResult,
) -> Result<(), &'static str> {
    if mutation::is_operation(&resource.operation) {
        return mutation::check_result(resource, result);
    }
    if shortcuts::is_write(&resource.operation) { return shortcuts::check_result(resource, result); }
    let request = ReadRequest::parse(resource)?;
    result
        .validate()
        .map_err(|_| "remote.resource_response_invalid")?;
    if result.content_id != resource.content_id || result.operation != resource.operation {
        return Err("remote.resource_response_binding_invalid");
    }
    request.check_result(&result.data)
}

pub(super) fn error_metadata(code: &str) -> Option<(ErrorCategory, Retryability, ErrorSeverity)> {
    let (category, retryability, severity) = match code {
        "local_files.invalid_request" => (
            ErrorCategory::Validation,
            Retryability::Never,
            ErrorSeverity::Warning,
        ),
        "local_files.denied" => (
            ErrorCategory::Authorization,
            Retryability::Manual,
            ErrorSeverity::Warning,
        ),
        "local_files.not_found" => (
            ErrorCategory::NotFound,
            Retryability::Manual,
            ErrorSeverity::Warning,
        ),
        "local_files.browse_location_changed" => (
            ErrorCategory::Conflict,
            Retryability::Manual,
            ErrorSeverity::Warning,
        ),
        "local_files.stale_reference" | "local_files.conflict" => (
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "local_files.unavailable" | "local_files.storage_unavailable" | "local_files.window_release_pending" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "local_files.limit_exceeded" => (
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "local_files.storage_integrity" => (
            ErrorCategory::Integrity,
            Retryability::Never,
            ErrorSeverity::Error,
        ),
        "local_files.intake_uncertain" | "local_files.effect_uncertain" => (
            ErrorCategory::Internal,
            Retryability::Manual,
            ErrorSeverity::Error,
        ),
        _ => return None,
    };
    Some((category, retryability, severity))
}

fn require_service(
    page: &WorkspacePageDeclaration,
    session_workspace: &str,
    request_workspace: &str,
) -> Result<(), &'static str> {
    if page.kind != WorkspaceEntryKind::Server
        || page.workspace_id != session_workspace
        || request_workspace != session_workspace
    {
        return Err("remote.resource_binding_invalid");
    }
    if !page.fixed_modules.iter().any(|module| {
        module.module_id == CONTENT_ID
            && module.kind == WorkspaceFixedModuleKind::LocalFiles
            && module.availability == WorkspacePageAvailability::Available
            && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
    }) {
        return Err("remote.resource_forbidden");
    }
    Ok(())
}

fn connection_epoch(scope: &AuthenticatedInterconnectScope) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(scope.epoch.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(bytes).max(1)
}

pub(super) fn page_for_session(
    context: &ServerHostContext,
    request: &ServerWorkspacePageRequest,
    metadata_supported: bool,
    profile: super::ServerContentProfile,
    fallback: &'static str,
) -> Result<WorkspacePageDeclaration, &'static str> {
    let mut page = context
        .page_store
        .page_for_session(request)
        .map_err(|error| map_workspace_page_error_or(error, fallback))?;
    if profile.is_mobile() {
        profile.restrict_authorization_page(&mut page);
        page.validate().map_err(|_| "remote.response_invalid")?;
        return Ok(page);
    }
    let availability = match context.file_source.as_ref() {
        Some(source) => {
            if request.workspace_id != source.license.claims.workspace_id {
                return Err("remote.request_context_changed");
            }
            source.availability()?
        }
        None => WorkspacePageAvailability::Missing,
    };
    append_declaration(&mut page, availability, metadata_supported);
    if let Some((app, scope, service)) = context.authorization_app.as_ref()
        .zip(context.authorization_scope.as_ref()).zip(context.remote_components.as_ref())
        .map(|((app, scope), service)| (app, scope, service)) {
        super::check_host_authorization_source(context, app, scope)?;
        crate::remote_component_ports::with_captured_ports(app, scope, |ports| {
            for slot in &mut page.components {
                if slot.availability == WorkspacePageAvailability::Available
                    && !service.supports_component_with_standard_tools(&slot.component_id, ports) {
                    slot.availability = WorkspacePageAvailability::Incompatible;
                }
            }
            // Verify the same bound catalog used by create/activate; policy
            // blocked or unpublished entries are never promoted here.
            service.catalog_for_page_with_standard_tools(&page, ports)?;
            Ok(())
        })?;
        super::check_host_authorization_source(context, app, scope)?;
    }
    page.validate()
        .map_err(|_| "remote.workspace_page_unavailable")?;
    Ok(page)
}

fn service_availability(
    mut check_source: impl FnMut() -> Result<(), &'static str>,
    facade_installed: bool,
) -> Result<WorkspacePageAvailability, &'static str> {
    check_source()?;
    let availability = if facade_installed {
        WorkspacePageAvailability::Available
    } else {
        WorkspacePageAvailability::Missing
    };
    // Optional navigation never initializes or waits for the file executor.
    check_source()?;
    Ok(availability)
}

fn append_declaration(
    page: &mut WorkspacePageDeclaration,
    availability: WorkspacePageAvailability,
    metadata_supported: bool,
) {
    remove_declaration(page);
    // Existing workspace content remains usable when the fixed page is full.
    if metadata_supported && page.fixed_modules.len() < WORKSPACE_PAGE_MAX_FIXED_MODULES {
        page.fixed_modules.push(WorkspaceFixedModuleDeclaration {
            module_id: CONTENT_ID.to_owned(),
            display_name: "Files".to_owned(),
            kind: WorkspaceFixedModuleKind::LocalFiles,
            availability,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
    }
}

fn remove_declaration(page: &mut WorkspacePageDeclaration) {
    page.fixed_modules.retain(|module| {
        module.module_id != CONTENT_ID && module.kind != WorkspaceFixedModuleKind::LocalFiles
    });
}

#[cfg(test)]
#[path = "interconnect_file_projection/tests.rs"]
mod tests;

#[cfg(test)]
pub(super) fn legacy_page_parses(page: &WorkspacePageDeclaration) -> bool {
    tests::legacy_page_parses(page)
}
