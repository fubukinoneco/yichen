use std::collections::BTreeMap;
use std::sync::Mutex;

use yichen_contracts::{
    WORKSPACE_CATALOG_SCHEMA_VERSION, WorkspaceCachedRole, WorkspaceConnectionState,
    WorkspaceEntry, WorkspaceEntryKind, WorkspaceListResult, WorkspacePageDeclaration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspacePageResolution {
    Local,
    Remote(WorkspacePageDeclaration),
}

#[derive(Debug, Clone)]
struct RemoteWorkspaceRecord {
    entry: WorkspaceEntry,
    page: Option<WorkspacePageDeclaration>,
    epoch: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct RemoteWorkspaceScope {
    owner_workspace_id: String,
    owner_epoch: u64,
    selection_epoch: u64,
    workspace_id: String,
    projection_epoch: Option<u64>,
}

/// Only an already accepted native task may retain a source independently of
/// the displayed page. Connection and owner generations remain mandatory.
#[derive(Debug, Clone)]
pub(crate) struct TaskSourceScope {
    owner_workspace_id: String,
    owner_epoch: u64,
    workspace_id: String,
    projection_epoch: u64,
    server_id: String,
}

#[derive(Default)]
struct WorkspaceDirectory {
    owner_epoch: u64,
    selection_epoch: u64,
    projection_epoch: u64,
    owner_workspace_id: Option<String>,
    active_workspace_id: Option<String>,
    local_display_name: Option<String>,
    remote: BTreeMap<String, RemoteWorkspaceRecord>,
}

/// Identity-scoped directory of remote workspace projections.
///
/// Remote declarations are kept outside the local component/mod registries. The
/// interconnection adapter may replace these projections after authentication;
/// consumers can only read the exact selected projection and never a local
/// substitute.
#[derive(Default)]
pub struct DesktopWorkspaceState {
    inner: Mutex<WorkspaceDirectory>,
}

impl DesktopWorkspaceState {
    pub fn set_local_display_name(
        &self,
        local_workspace_id: &str,
        display_name: String,
    ) -> Result<(), &'static str> {
        yichen_contracts::PersonalWorkspaceNameSetRequest {
            display_name: display_name.clone(),
        }
        .validate()
        .map_err(|_| "workspace.name_invalid")?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        bind_owner(&mut inner, local_workspace_id);
        inner.local_display_name = Some(display_name);
        Ok(())
    }

    pub fn list(&self, local_workspace_id: &str) -> Result<WorkspaceListResult, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        bind_owner(&mut inner, local_workspace_id);
        normalize_active(&mut inner, local_workspace_id);
        let active_workspace_id = inner
            .active_workspace_id
            .clone()
            .unwrap_or_else(|| local_workspace_id.to_owned());
        let mut entries = Vec::with_capacity(inner.remote.len() + 1);
        entries.push(WorkspaceEntry {
            workspace_id: local_workspace_id.to_owned(),
            display_name: inner.local_display_name.clone().unwrap_or_else(|| {
                crate::interconnect_preferences::DEFAULT_PERSONAL_WORKSPACE_NAME.to_owned()
            }),
            kind: WorkspaceEntryKind::LocalPersonal,
            connection_state: WorkspaceConnectionState::Local,
            is_current: active_workspace_id == local_workspace_id,
            server_id: None,
            device_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
            cached_role_id: Some("core_administrator".to_owned()),
            cached_role_display_name: Some("核心管理员".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(1),
            last_diagnostic: None,
        });
        entries.extend(inner.remote.values().map(|record| {
            let mut entry = record.entry.clone();
            entry.is_current = entry.workspace_id == active_workspace_id;
            entry
        }));
        entries.sort_by(|left, right| left.workspace_id.cmp(&right.workspace_id));
        let result = WorkspaceListResult {
            schema_version: WORKSPACE_CATALOG_SCHEMA_VERSION,
            entries,
            active_workspace_id: Some(active_workspace_id),
        };
        result.validate().map_err(|_| "workspace.catalog_invalid")?;
        Ok(result)
    }

    pub fn switch(
        &self,
        local_workspace_id: &str,
        target_workspace_id: &str,
    ) -> Result<WorkspaceListResult, &'static str> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "workspace.directory_unavailable")?;
            bind_owner(&mut inner, local_workspace_id);
            if target_workspace_id != local_workspace_id {
                let record = inner
                    .remote
                    .get(target_workspace_id)
                    .ok_or("workspace.remote_projection_unavailable")?;
                if record.entry.connection_state != WorkspaceConnectionState::Connected {
                    return Err("workspace.remote_connection_required");
                }
                if record.page.is_none() {
                    return Err("workspace.remote_projection_unavailable");
                }
            }
            inner.active_workspace_id = Some(target_workspace_id.to_owned());
            inner.selection_epoch = inner.selection_epoch.saturating_add(1);
        }
        self.list(local_workspace_id)
    }

    pub fn resolve_page(
        &self,
        local_workspace_id: &str,
        requested_workspace_id: &str,
    ) -> Result<WorkspacePageResolution, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        bind_owner(&mut inner, local_workspace_id);
        normalize_active(&mut inner, local_workspace_id);
        if inner.active_workspace_id.as_deref() != Some(requested_workspace_id) {
            return Err("workspace.page_not_active");
        }
        if requested_workspace_id == local_workspace_id {
            return Ok(WorkspacePageResolution::Local);
        }
        inner
            .remote
            .get(requested_workspace_id)
            .and_then(|record| record.page.clone())
            .map(WorkspacePageResolution::Remote)
            .ok_or("workspace.remote_projection_unavailable")
    }

    pub(crate) fn capture_remote_scope(
        &self,
        local_workspace_id: &str,
        requested_workspace_id: &str,
        require_active: bool,
    ) -> Result<(RemoteWorkspaceScope, Option<WorkspacePageDeclaration>), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        bind_owner(&mut inner, local_workspace_id);
        normalize_active(&mut inner, local_workspace_id);
        if requested_workspace_id == local_workspace_id {
            return Err("remote.capability_workspace_mismatch");
        }
        if require_active && inner.active_workspace_id.as_deref() != Some(requested_workspace_id) {
            return Err("workspace.page_not_active");
        }
        let record = inner.remote.get(requested_workspace_id);
        Ok((
            RemoteWorkspaceScope {
                owner_workspace_id: local_workspace_id.to_owned(),
                owner_epoch: inner.owner_epoch,
                selection_epoch: inner.selection_epoch,
                workspace_id: requested_workspace_id.to_owned(),
                projection_epoch: record.map(|record| record.epoch),
            },
            record.and_then(|record| record.page.clone()),
        ))
    }

    pub(crate) fn check_remote_scope(
        &self,
        scope: &RemoteWorkspaceScope,
    ) -> Result<(), &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        check_remote_scope(&inner, scope)
    }

    pub(crate) fn capture_accepted_task_source_scope(&self, local_workspace_id: &str,
        descriptor: &yichen_contracts::UnifiedTransferDescriptor, server_id: &str) -> Result<TaskSourceScope, &'static str> {
        descriptor.validate().map_err(|_| "remote.response_binding_invalid")?;
        let inner = self.inner.lock().map_err(|_| "workspace.directory_unavailable")?;
        let record = inner.remote.get(&descriptor.identity.source_id).ok_or("workspace.remote_projection_unavailable")?;
        let scope = TaskSourceScope { owner_workspace_id: local_workspace_id.into(), owner_epoch: inner.owner_epoch,
            workspace_id: descriptor.identity.source_id.clone(), projection_epoch: record.epoch, server_id: server_id.into() };
        check_task_source_scope(&inner, &scope)?;
        Ok(scope)
    }

    pub(crate) fn retain_accepted_task_source_scope(&self, admitted: &RemoteWorkspaceScope,
        descriptor: &yichen_contracts::UnifiedTransferDescriptor, server_id: &str) -> Result<TaskSourceScope, &'static str> {
        descriptor.validate().map_err(|_| "remote.response_binding_invalid")?;
        if descriptor.identity.source_id != admitted.workspace_id { return Err("remote.response_binding_invalid"); }
        let inner = self.inner.lock().map_err(|_| "workspace.directory_unavailable")?;
        let scope = TaskSourceScope { owner_workspace_id: admitted.owner_workspace_id.clone(), owner_epoch: admitted.owner_epoch,
            workspace_id: admitted.workspace_id.clone(), projection_epoch: admitted.projection_epoch.ok_or("remote.request_context_changed")?,
            server_id: server_id.into() };
        check_task_source_scope(&inner, &scope)?;
        Ok(scope)
    }

    pub(crate) fn check_task_source_scope(&self, scope: &TaskSourceScope) -> Result<(), &'static str> {
        let inner = self.inner.lock().map_err(|_| "workspace.directory_unavailable")?;
        check_task_source_scope(&inner, scope)
    }

    pub(crate) fn refresh_task_source_projection_if_current(&self, scope: &TaskSourceScope,
        mut entry: WorkspaceEntry, page: WorkspacePageDeclaration) -> Result<(), &'static str> {
        validate_remote_projection(&scope.owner_workspace_id, &entry, &page)?;
        if entry.workspace_id != scope.workspace_id || entry.server_id.as_deref() != Some(scope.server_id.as_str()) {
            return Err("remote.request_context_changed");
        }
        let mut inner = self.inner.lock().map_err(|_| "workspace.directory_unavailable")?;
        check_task_source_scope(&inner, scope)?;
        entry.is_current = false;
        inner.remote.insert(scope.workspace_id.clone(), RemoteWorkspaceRecord { entry, page: Some(page), epoch: scope.projection_epoch });
        Ok(())
    }

    /// Response commits never bind an owner. A previous selection, connection
    /// or authenticated directory generation is rejected even after an ABA switch.
    pub(crate) fn install_remote_projection_if_current(
        &self,
        scope: &RemoteWorkspaceScope,
        entry: WorkspaceEntry,
        page: WorkspacePageDeclaration,
        activate: bool,
    ) -> Result<(), &'static str> {
        self.commit_remote_projection(scope, entry, page, activate, true)
    }

    pub(crate) fn refresh_remote_projection_if_current(
        &self,
        scope: &RemoteWorkspaceScope,
        entry: WorkspaceEntry,
        page: WorkspacePageDeclaration,
    ) -> Result<(), &'static str> {
        self.commit_remote_projection(scope, entry, page, false, false)
    }

    fn commit_remote_projection(
        &self,
        scope: &RemoteWorkspaceScope,
        mut entry: WorkspaceEntry,
        page: WorkspacePageDeclaration,
        activate: bool,
        new_connection: bool,
    ) -> Result<(), &'static str> {
        validate_remote_projection(&scope.owner_workspace_id, &entry, &page)?;
        if entry.workspace_id != scope.workspace_id {
            return Err("remote.request_context_changed");
        }
        entry.is_current = false;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        check_remote_scope(&inner, scope)?;
        let epoch = if new_connection {
            inner.projection_epoch = inner.projection_epoch.saturating_add(1);
            inner.projection_epoch
        } else {
            scope
                .projection_epoch
                .ok_or("remote.request_context_changed")?
        };
        inner.remote.insert(
            entry.workspace_id.clone(),
            RemoteWorkspaceRecord {
                entry,
                page: Some(page),
                epoch,
            },
        );
        if activate {
            inner.active_workspace_id = Some(scope.workspace_id.clone());
            inner.selection_epoch = inner.selection_epoch.saturating_add(1);
        }
        Ok(())
    }

    pub(crate) fn remember_disconnected_if_current(
        &self,
        scope: &RemoteWorkspaceScope,
        mut entry: WorkspaceEntry,
    ) -> Result<(), &'static str> {
        validate_disconnected_entry(&scope.owner_workspace_id, &entry)?;
        if entry.workspace_id != scope.workspace_id {
            return Err("remote.request_context_changed");
        }
        entry.is_current = false;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        check_remote_scope(&inner, scope)?;
        inner.projection_epoch = inner.projection_epoch.saturating_add(1);
        let epoch = inner.projection_epoch;
        inner.remote.insert(
            entry.workspace_id.clone(),
            RemoteWorkspaceRecord {
                entry,
                page: None,
                epoch,
            },
        );
        normalize_active(&mut inner, &scope.owner_workspace_id);
        Ok(())
    }

    /// Keeps a discovered but currently disconnected workspace in the switcher.
    /// Reconnection must install a fresh authenticated projection before switch.
    pub fn remember_disconnected_workspace(
        &self,
        local_workspace_id: &str,
        mut entry: WorkspaceEntry,
    ) -> Result<(), &'static str> {
        validate_disconnected_entry(local_workspace_id, &entry)?;
        entry.is_current = false;
        entry
            .validate()
            .map_err(|_| "workspace.remote_entry_invalid")?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        bind_owner(&mut inner, local_workspace_id);
        inner.projection_epoch = inner.projection_epoch.saturating_add(1);
        let epoch = inner.projection_epoch;
        inner.remote.insert(
            entry.workspace_id.clone(),
            RemoteWorkspaceRecord {
                entry,
                page: None,
                epoch,
            },
        );
        normalize_active(&mut inner, local_workspace_id);
        Ok(())
    }

    /// Installs an authenticated remote catalog projection for one local identity.
    /// This is the integration point reserved for the remote-session adapter.
    pub fn install_remote_projection(
        &self,
        local_workspace_id: &str,
        mut entry: WorkspaceEntry,
        page: WorkspacePageDeclaration,
    ) -> Result<(), &'static str> {
        validate_remote_projection(local_workspace_id, &entry, &page)?;
        entry.is_current = false;
        entry
            .validate()
            .map_err(|_| "workspace.remote_projection_invalid")?;
        page.validate()
            .map_err(|_| "workspace.remote_projection_invalid")?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        bind_owner(&mut inner, local_workspace_id);
        inner.projection_epoch = inner.projection_epoch.saturating_add(1);
        let epoch = inner.projection_epoch;
        inner.remote.insert(
            entry.workspace_id.clone(),
            RemoteWorkspaceRecord {
                entry,
                page: Some(page),
                epoch,
            },
        );
        Ok(())
    }

    pub(crate) fn forget_remote_workspace_if_current(
        &self,
        scope: &RemoteWorkspaceScope,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        check_remote_scope(&inner, scope)?;
        if inner.remote.remove(&scope.workspace_id).is_none() {
            return Err("workspace.remote_projection_unavailable");
        }
        normalize_active(&mut inner, &scope.owner_workspace_id);
        Ok(())
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "workspace.directory_unavailable")?;
        *inner = WorkspaceDirectory {
            owner_epoch: inner.owner_epoch.saturating_add(1),
            selection_epoch: inner.selection_epoch.saturating_add(1),
            projection_epoch: inner.projection_epoch,
            ..WorkspaceDirectory::default()
        };
        Ok(())
    }
}

fn bind_owner(inner: &mut WorkspaceDirectory, local_workspace_id: &str) {
    if inner.owner_workspace_id.as_deref() != Some(local_workspace_id) {
        *inner = WorkspaceDirectory {
            owner_epoch: inner.owner_epoch.saturating_add(1),
            selection_epoch: inner.selection_epoch.saturating_add(1),
            projection_epoch: inner.projection_epoch,
            owner_workspace_id: Some(local_workspace_id.to_owned()),
            active_workspace_id: Some(local_workspace_id.to_owned()),
            local_display_name: None,
            remote: BTreeMap::new(),
        };
    }
}

fn normalize_active(inner: &mut WorkspaceDirectory, local_workspace_id: &str) {
    let active_is_valid = inner.active_workspace_id.as_deref().is_some_and(|active| {
        active == local_workspace_id
            || inner.remote.get(active).is_some_and(|record| {
                record.entry.connection_state == WorkspaceConnectionState::Connected
                    && record.page.is_some()
            })
    });
    if !active_is_valid {
        inner.active_workspace_id = Some(local_workspace_id.to_owned());
        inner.selection_epoch = inner.selection_epoch.saturating_add(1);
    }
}

fn check_remote_scope(
    inner: &WorkspaceDirectory,
    scope: &RemoteWorkspaceScope,
) -> Result<(), &'static str> {
    if inner.owner_workspace_id.as_deref() != Some(scope.owner_workspace_id.as_str())
        || inner.owner_epoch != scope.owner_epoch
        || inner.selection_epoch != scope.selection_epoch
        || inner
            .remote
            .get(&scope.workspace_id)
            .map(|record| record.epoch)
            != scope.projection_epoch
    {
        return Err("remote.request_context_changed");
    }
    Ok(())
}

fn check_task_source_scope(inner: &WorkspaceDirectory, scope: &TaskSourceScope) -> Result<(), &'static str> {
    if inner.owner_workspace_id.as_deref() != Some(scope.owner_workspace_id.as_str()) || inner.owner_epoch != scope.owner_epoch {
        return Err("remote.request_context_changed");
    }
    let record = inner.remote.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
    if record.epoch != scope.projection_epoch || record.entry.connection_state != WorkspaceConnectionState::Connected
        || record.entry.kind != WorkspaceEntryKind::Server || record.entry.server_id.as_deref() != Some(scope.server_id.as_str())
        || record.page.as_ref().is_none_or(|page| page.workspace_id != scope.workspace_id || page.kind != WorkspaceEntryKind::Server) {
        return Err("remote.request_context_changed");
    }
    Ok(())
}

fn validate_disconnected_entry(
    local_workspace_id: &str,
    entry: &WorkspaceEntry,
) -> Result<(), &'static str> {
    if entry.workspace_id == local_workspace_id
        || entry.kind == WorkspaceEntryKind::LocalPersonal
        || matches!(
            entry.connection_state,
            WorkspaceConnectionState::Local | WorkspaceConnectionState::Connected
        )
    {
        return Err("workspace.remote_entry_invalid");
    }
    entry
        .validate()
        .map_err(|_| "workspace.remote_entry_invalid")
}

fn validate_remote_projection(
    local_workspace_id: &str,
    entry: &WorkspaceEntry,
    page: &WorkspacePageDeclaration,
) -> Result<(), &'static str> {
    if entry.workspace_id == local_workspace_id
        || entry.kind == WorkspaceEntryKind::LocalPersonal
        || entry.connection_state != WorkspaceConnectionState::Connected
        || entry.workspace_id != page.workspace_id
        || entry.display_name != page.display_name
        || entry.public_description != page.public_description
        || entry.kind != page.kind
    {
        return Err("workspace.remote_projection_invalid");
    }
    entry
        .validate()
        .map_err(|_| "workspace.remote_projection_invalid")?;
    page.validate()
        .map_err(|_| "workspace.remote_projection_invalid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        WORKSPACE_PAGE_SCHEMA_VERSION, WorkspaceFixedModuleDeclaration, WorkspaceFixedModuleKind,
        WorkspacePageAvailability,
    };

    #[test]
    fn accepted_task_source_survives_page_switch_but_not_connection_or_owner_rotation() {
        let state = DesktopWorkspaceState::default();
        let (entry, page) = remote_projection();
        state.list("personal.01").unwrap();
        let (initial, _) = state.capture_remote_scope("personal.01", &entry.workspace_id, false).unwrap();
        state.install_remote_projection_if_current(&initial, entry.clone(), page.clone(), true).unwrap();
        let (admission, _) = state.capture_remote_scope("personal.01", &entry.workspace_id, true).unwrap();
        let object = yichen_contracts::TransferObjectRef { domain: "system.local_file_manager".into(),
            object_id: "file".into(), version: "original".into(), binding_generation: 1 };
        let descriptor = yichen_contracts::UnifiedTransferDescriptor {
            identity: yichen_contracts::UnifiedTransferIdentity { protocol_version: 1, source_id: entry.workspace_id.clone(),
                transfer_id: "accepted".into(), idempotency_key: "original-op".into() },
            direction: yichen_contracts::TransferDirection::Download, source: object.clone(), sink: object,
            total_bytes: 8, chunk_bytes: 4, checksum_algorithm: yichen_contracts::TransferChecksumAlgorithm::Sha256, expected_sha256: None,
        };
        let task = state.retain_accepted_task_source_scope(&admission, &descriptor, "server.01").unwrap();
        state.switch("personal.01", "personal.01").unwrap();
        assert_eq!(state.check_remote_scope(&admission), Err("remote.request_context_changed"));
        state.check_task_source_scope(&task).unwrap();
        state.refresh_task_source_projection_if_current(&task, entry.clone(), page.clone()).unwrap();
        let (current, _) = state.capture_remote_scope("personal.01", &entry.workspace_id, false).unwrap();
        state.install_remote_projection_if_current(&current, entry.clone(), page.clone(), false).unwrap();
        assert_eq!(state.check_task_source_scope(&task), Err("remote.request_context_changed"));
        let current = state.capture_accepted_task_source_scope("personal.01", &descriptor, "server.01").unwrap();
        state.list("other-owner").unwrap();
        assert_eq!(state.check_task_source_scope(&current), Err("remote.request_context_changed"));
    }

    fn remote_projection() -> (WorkspaceEntry, WorkspacePageDeclaration) {
        let entry = WorkspaceEntry {
            workspace_id: "server.family".to_owned(),
            display_name: "Family workspace".to_owned(),
            kind: WorkspaceEntryKind::Server,
            connection_state: WorkspaceConnectionState::Connected,
            is_current: false,
            server_id: Some("server.01".to_owned()),
            device_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::Member),
            cached_role_id: Some("member".to_owned()),
            cached_role_display_name: Some("普通用户".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(1),
            last_diagnostic: None,
        };
        let page = WorkspacePageDeclaration {
            public_description: None,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: entry.workspace_id.clone(),
            display_name: entry.display_name.clone(),
            kind: entry.kind,
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: "system.repository".to_owned(),
                display_name: "Shared modules".to_owned(),
                kind: WorkspaceFixedModuleKind::Repository,
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(yichen_contracts::WorkspaceModuleServiceMode::WorkspaceService),
            }],
            components: Vec::new(),
            channels: Vec::new(),
            missing_components: Vec::new(),
        };
        (entry, page)
    }

    #[test]
    fn directory_defaults_to_the_authenticated_local_workspace() {
        let state = DesktopWorkspaceState::default();
        let list = state.list("personal.01").expect("list");
        assert_eq!(list.active_workspace_id.as_deref(), Some("personal.01"));
        assert_eq!(list.entries.len(), 1);
        assert_eq!(
            state.resolve_page("personal.01", "personal.01"),
            Ok(WorkspacePageResolution::Local)
        );
    }

    #[test]
    fn scoped_remote_commits_reject_selection_aba_forget_and_owner_changes() {
        let state = DesktopWorkspaceState::default();
        let (entry, page) = remote_projection();
        state
            .install_remote_projection("personal.01", entry.clone(), page.clone())
            .unwrap();
        state.switch("personal.01", &entry.workspace_id).unwrap();
        let (old, _) = state
            .capture_remote_scope("personal.01", &entry.workspace_id, true)
            .unwrap();
        state.switch("personal.01", "personal.01").unwrap();
        state.switch("personal.01", &entry.workspace_id).unwrap();
        assert_eq!(
            state.refresh_remote_projection_if_current(&old, entry.clone(), page.clone()),
            Err("remote.request_context_changed")
        );
        let (before_forget, _) = state
            .capture_remote_scope("personal.01", &entry.workspace_id, true)
            .unwrap();
        state
            .forget_remote_workspace_if_current(&before_forget)
            .unwrap();
        assert_eq!(
            state.install_remote_projection_if_current(
                &before_forget,
                entry.clone(),
                page.clone(),
                false
            ),
            Err("remote.request_context_changed")
        );
        state.list("personal.02").unwrap();
        assert_eq!(
            state.install_remote_projection_if_current(&before_forget, entry, page, false),
            Err("remote.request_context_changed")
        );
        assert_eq!(state.list("personal.02").unwrap().entries.len(), 1);
    }

    #[test]
    fn concurrent_reads_share_a_connection_epoch_but_reconnect_invalidates_it() {
        let state = DesktopWorkspaceState::default();
        let (entry, page) = remote_projection();
        state
            .install_remote_projection("personal.01", entry.clone(), page.clone())
            .unwrap();
        state.switch("personal.01", &entry.workspace_id).unwrap();
        let (first, _) = state
            .capture_remote_scope("personal.01", &entry.workspace_id, true)
            .unwrap();
        let (second, _) = state
            .capture_remote_scope("personal.01", &entry.workspace_id, true)
            .unwrap();
        state
            .refresh_remote_projection_if_current(&first, entry.clone(), page.clone())
            .unwrap();
        state
            .refresh_remote_projection_if_current(&second, entry.clone(), page.clone())
            .unwrap();
        state.check_remote_scope(&first).unwrap();
        state
            .install_remote_projection_if_current(&first, entry, page, false)
            .unwrap();
        assert_eq!(
            state.check_remote_scope(&second),
            Err("remote.request_context_changed")
        );
    }

    #[test]
    fn local_name_is_identity_scoped_and_authenticated_description_preserves_alias() {
        let state = DesktopWorkspaceState::default();
        state
            .set_local_display_name("personal.01", "Research desk".into())
            .expect("local name");
        assert_eq!(
            state.list("personal.01").expect("list").entries[0].display_name,
            "Research desk"
        );
        let (mut entry, mut page) = remote_projection();
        entry.local_alias = Some("My local alias".into());
        entry.display_name = "New canonical name".into();
        entry.public_description = Some("Public research".into());
        page.display_name.clone_from(&entry.display_name);
        page.public_description
            .clone_from(&entry.public_description);
        state
            .install_remote_projection("personal.01", entry, page.clone())
            .expect("authenticated page");
        let selected = state
            .switch("personal.01", &page.workspace_id)
            .expect("select");
        let remote = selected
            .entries
            .iter()
            .find(|entry| entry.workspace_id == page.workspace_id)
            .expect("remote");
        assert_eq!(remote.display_name, page.display_name);
        assert_eq!(remote.public_description, page.public_description);
        assert_eq!(remote.local_alias.as_deref(), Some("My local alias"));
        assert_eq!(
            state.list("personal.02").expect("other identity").entries[0].display_name,
            crate::interconnect_preferences::DEFAULT_PERSONAL_WORKSPACE_NAME
        );
        let legacy_page: WorkspacePageDeclaration = serde_json::from_value({
            let mut value = serde_json::to_value(page).expect("wire");
            value
                .as_object_mut()
                .expect("object")
                .remove("public_description");
            value
        })
        .expect("legacy page without description");
        assert!(legacy_page.public_description.is_none());
    }

    #[test]
    fn selected_remote_workspace_returns_only_its_authenticated_projection() {
        let state = DesktopWorkspaceState::default();
        let (entry, page) = remote_projection();
        state
            .install_remote_projection("personal.01", entry, page.clone())
            .expect("projection");
        let list = state
            .switch("personal.01", "server.family")
            .expect("switch");
        assert_eq!(list.active_workspace_id.as_deref(), Some("server.family"));
        assert_eq!(
            state
                .resolve_page("personal.01", "server.family")
                .expect("page"),
            WorkspacePageResolution::Remote(page)
        );
        assert_eq!(
            state.resolve_page("personal.01", "personal.01"),
            Err("workspace.page_not_active")
        );
    }

    #[test]
    fn invalid_remote_projection_is_rejected_instead_of_falling_back_local() {
        let state = DesktopWorkspaceState::default();
        let (entry, mut page) = remote_projection();
        page.fixed_modules[0] = WorkspaceFixedModuleDeclaration {
            module_id: "system.settings".to_owned(),
            display_name: "Remote settings".to_owned(),
            kind: WorkspaceFixedModuleKind::Settings,
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(yichen_contracts::WorkspaceModuleServiceMode::WorkspaceService),
        };
        assert_eq!(
            state.install_remote_projection("personal.01", entry, page),
            Err("workspace.remote_projection_invalid")
        );
        assert_eq!(
            state.switch("personal.01", "server.family"),
            Err("workspace.remote_projection_unavailable")
        );
    }

    #[test]
    fn disconnected_workspace_stays_visible_but_cannot_reuse_a_local_page() {
        let state = DesktopWorkspaceState::default();
        let (mut entry, _) = remote_projection();
        entry.connection_state = WorkspaceConnectionState::Disconnected;
        state
            .remember_disconnected_workspace("personal.01", entry)
            .expect("remembered entry");
        let list = state.list("personal.01").expect("list");
        assert_eq!(list.entries.len(), 2);
        assert_eq!(
            state.switch("personal.01", "server.family"),
            Err("workspace.remote_connection_required")
        );
        assert_eq!(
            state.resolve_page("personal.01", "server.family"),
            Err("workspace.page_not_active")
        );
    }

    #[test]
    fn changing_local_identity_drops_remote_catalog_and_selection() {
        let state = DesktopWorkspaceState::default();
        let (entry, page) = remote_projection();
        state
            .install_remote_projection("personal.01", entry, page)
            .expect("projection");
        state
            .switch("personal.01", "server.family")
            .expect("switch");
        let list = state.list("personal.02").expect("new owner list");
        assert_eq!(list.entries.len(), 1);
        assert_eq!(list.active_workspace_id.as_deref(), Some("personal.02"));
    }
}
