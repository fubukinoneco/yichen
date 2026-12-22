//! Captured native composition for the one personal file owner. No wire role,
//! filesystem path, database transaction or global last-login fallback is used.

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}},
};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    LocalFileEffectReceipt, ServerFileAction, ServerFileActionDecision, ServerMemberAuthorization, ServerSessionEstablished,
};
use yichen_local_files::{
    FileAuthorizationStamp, FileAuthorizationTarget, FileError, LocalFileActionSnapshot,
    LocalFileAuthorizationPort, LocalFileHostBinding, LocalFileManager, PostgresLocalFileStore,
    TrustedFileActor, LocalFileDirectoryCatalogRoot,
};
use yichen_server::{
    PostgresServerAuthorizationStore, ServerAuthorizationCatalog, ServerAuthorizationError,
    ServerAuthorizedEffectError, ServerFileAuthorizationTarget, ServerFileRootDefinition,
    SharedMemberContext, TrustedLocalOwnerContext, ServerPublishedRootsUpdate, ServerAuthorizationActor,
};

use crate::{
    auth::{AuthenticatedInterconnectScope, DesktopIdentityState},
    interconnect_runtime::DesktopInterconnectState,
    postgres::DesktopPostgresState,
};

mod owner_cache;
pub(crate) use owner_cache::DesktopLocalFilesState;
#[cfg(test)]
mod action_snapshot_tests;

#[derive(Clone)]
pub(crate) struct CapturedLocalFileDomain {
    pub manager: Arc<LocalFileManager>,
    pub actor: TrustedFileActor,
    authorization: Arc<DesktopFileAuthorization>,
}
impl CapturedLocalFileDomain {
    pub(crate) fn validate_current_scope(&self) -> Result<(), FileError> {
        self.authorization.validate_scope()
    }

    /// The caller is an authenticated native server adapter, never a command DTO.
    /// A1 independently checks the exact current session/member/device again.
    pub(crate) fn for_authenticated_server_session(
        &self,
        session: &ServerSessionEstablished,
        connection_epoch: u64,
    ) -> Result<Self, FileError> {
        session.validate().map_err(|_| FileError::InvalidRequest)?;
        let shared = self.authorization.shared_store(true)?;
        if session.workspace_id != shared.workspace_id
            || session.server_id != shared.server_id
            || connection_epoch == 0
        {
            return Err(FileError::Denied);
        }
        let actor = TrustedFileActor::ServerMember {
            workspace_id: session.workspace_id.clone(),
            session_id: session.session_id.clone(),
            member_id: session.member_id.clone(),
            device_id: session.device_id.clone(),
            connection_epoch,
        };
        self.authorization.action_snapshot(&actor)?;
        self.ensure_owned_shared_source(&shared.workspace_id)?;
        self.validate_current_scope()?;
        Ok(Self {
            manager: self.manager.clone(),
            actor,
            authorization: self.authorization.clone(),
        })
    }
    pub(crate) fn ensure_owned_shared_source(
        &self,
        actual_workspace: &str,
    ) -> Result<(), FileError> {
        self.validate_current_scope()?;
        let source = self.manager.shared_source_binding()?;
        match source.workspace_id.as_deref() {
            Some(current) if current == actual_workspace => Ok(()),
            Some(_) => Err(FileError::Conflict),
            None => {
                // The adapter, not this identifier, proves the actual owner/source.
                let operation = format!("native-source-attach.{actual_workspace}");
                self.manager.attach_shared_source(
                    &self.authorization.local_actor(),
                    &operation,
                    actual_workspace,
                    source.version,
                )?;
                self.validate_current_scope()
            }
        }
    }
}

pub(crate) fn captured_owner_domain(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<CapturedLocalFileDomain, FileError> {
    app.state::<DesktopLocalFilesState>().for_scope(app, scope)
}

pub(crate) fn captured_component_asset_parent(
    app: &AppHandle, scope: &AuthenticatedInterconnectScope,
) -> Result<(CapturedLocalFileDomain, yichen_file_worker::RemoteDirectory), FileError> {
    let domain = captured_owner_domain(app, scope)?;
    domain.validate_current_scope()?;
    let parent = domain.manager.open_native_owner_storage_parent(&domain.actor,
        scope.profile.paths().personal_workspace_directory())?;
    domain.validate_current_scope()?;
    Ok((domain, parent))
}
#[derive(Clone)]
struct QualifiedSharedStore {
    workspace_id: String,
    server_id: String,
    owner: TrustedLocalOwnerContext,
    store: Arc<PostgresServerAuthorizationStore>,
}
struct DesktopFileAuthorization {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    storage_generation: crate::postgres::WorkspaceStorageGeneration,
    manager: Mutex<Weak<LocalFileManager>>,
    terminal: Arc<AtomicBool>,
}
impl DesktopFileAuthorization {
    fn validate_scope(&self) -> Result<(), FileError> {
        if self.terminal.load(Ordering::Acquire) || !self.storage_generation.is_current() {
            return Err(FileError::Unavailable);
        }
        check_scope(&self.app, &self.scope)
    }
    fn local_actor(&self) -> TrustedFileActor {
        TrustedFileActor::LocalOwner {
            owner_id: self.scope.native.owner_person_id.clone(),
            personal_workspace_id: self.scope.native.personal_workspace_id.clone(),
            device_id: self.scope.native.device_id.clone(),
        }
    }
    fn qualify_actor(&self, actor: &TrustedFileActor) -> Result<(), FileError> {
        self.validate_scope()?;
        if actor.is_local_owner() && actor != &self.local_actor() {
            return Err(FileError::Denied);
        }
        Ok(())
    }
    fn shared_store(&self, require_listening: bool) -> Result<QualifiedSharedStore, FileError> {
        self.validate_scope()?;
        if require_listening
            && !self
                .app
                .state::<DesktopInterconnectState>()
                .server_snapshot()
                .map_err(runtime_error)?
                .is_available()
        {
            return Err(FileError::Unavailable);
        }
        let postgres = self.app.state::<DesktopPostgresState>();
        let license = postgres
            .primary_server_public_license()
            .map_err(runtime_error)?;
        let client = postgres
            .connect_primary_server_database_for_authorization_scope(&self.scope, &license)
            .map_err(runtime_error)?;
        self.validate_scope()?;
        let owner = TrustedLocalOwnerContext::from_trusted_host(
            license.claims.workspace_id.clone(),
            self.scope.native.owner_person_id.clone(),
            self.scope.native.device_id.clone(),
        )
        .map_err(authorization_error)?;
        let catalog =
            ServerAuthorizationCatalog::new(vec![], vec![]).map_err(authorization_error)?;
        // No persistent A1 connection/policy cache can outlive a descriptor-selected
        // server database change. Constructor data is never reconciled/installed.
        let shared = QualifiedSharedStore {
            workspace_id: license.claims.workspace_id,
            server_id: license.claims.server_id,
            owner,
            store: Arc::new(PostgresServerAuthorizationStore::new(client, catalog)),
        };
        self.validate_scope()?;
        Ok(shared)
    }
    fn member_context(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<(QualifiedSharedStore, SharedMemberContext, String, String), FileError> {
        self.qualify_actor(actor)?;
        let TrustedFileActor::ServerMember {
            workspace_id,
            session_id,
            member_id,
            device_id,
            ..
        } = actor
        else {
            return Err(FileError::Denied);
        };
        let shared = self.shared_store(true)?;
        if workspace_id != &shared.workspace_id {
            return Err(FileError::Denied);
        }
        let context = SharedMemberContext::from_authenticated_session(
            workspace_id.clone(),
            session_id.clone(),
        )
        .map_err(authorization_error)?;
        Ok((shared, context, member_id.clone(), device_id.clone()))
    }
    fn projection(&self, operation: &str) -> Result<Vec<ServerFileRootDefinition>, FileError> {
        let manager = self
            .manager
            .lock()
            .map_err(|_| FileError::Unavailable)?
            .upgrade()
            .ok_or(FileError::Unavailable)?;
        manager
            .root_authorization_projection_for_operation(&self.local_actor(), operation)
            .map(|roots| {
                roots
                    .into_iter()
                    .map(|root| ServerFileRootDefinition {
                        root_id: root.root_id,
                        security_generation: root.security_generation,
                        definition_version: root.definition_version,
                        published: root.published,
                        directory_anchors: root.directory_anchors,
                    })
                    .collect()
            })
    }
}
struct NativeActionSnapshot {
    key: String,
    member: Option<ServerMemberAuthorization>,
    catalog: Option<ServerAuthorizationCatalog>,
}
impl LocalFileActionSnapshot for NativeActionSnapshot {
    fn revision_key(&self) -> &str {
        &self.key
    }
    fn published_roots(&self) -> Option<Vec<LocalFileDirectoryCatalogRoot>> {
        self.catalog.as_ref().map(|catalog| catalog.published_file_roots().map(|root| LocalFileDirectoryCatalogRoot {
            root_id: root.root_id.clone(), security_generation: root.security_generation,
            definition_version: root.definition_version, directory_anchors: root.directory_anchors.clone(),
        }).collect())
    }
    fn list_candidates(&self) -> Option<Vec<LocalFileDirectoryCatalogRoot>> {
        match (&self.member, &self.catalog) {
            (Some(member), Some(catalog)) => Some(catalog.list_file_candidates(&member.snapshot)
                .into_iter().map(|root| LocalFileDirectoryCatalogRoot {
                    root_id: root.root_id, security_generation: root.security_generation,
                    definition_version: root.definition_version, directory_anchors: root.directory_anchors,
                }).collect()),
            (None, None) => None,
            _ => Some(Vec::new()),
        }
    }
    fn decision(&self, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<ServerFileActionDecision, FileError> {
        match (&self.member, &self.catalog) {
            (None, None) => Ok(ServerFileActionDecision::Allow),
            (Some(member), Some(catalog)) => Ok(catalog.file_decision(&member.snapshot, &server_target(target), action)),
            _ => Err(FileError::Denied),
        }
    }
    fn authorize(
        &self,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        match (&self.member, &self.catalog) {
            (None, None) => Ok(FileAuthorizationStamp { member_revision: 0 }),
            (Some(member), Some(catalog))
                if catalog.permits_file(&member.snapshot, &server_target(target), action) =>
            {
                Ok(FileAuthorizationStamp {
                    member_revision: member.revision,
                })
            }
            _ => Err(FileError::Denied),
        }
    }
    fn authorize_directory_delete_inheritance(
        &self,
        target: &FileAuthorizationTarget,
    ) -> Result<FileAuthorizationStamp, FileError> {
        match (&self.member, &self.catalog) {
            (Some(member), Some(catalog))
                if catalog.permits_directory_delete_inheritance(
                    &member.snapshot,
                    &server_target(target),
                ) =>
            {
                Ok(FileAuthorizationStamp {
                    member_revision: member.revision,
                })
            }
            _ => Err(FileError::Denied),
        }
    }
    fn authorize_directory_move_inheritance(
        &self,
        target: &FileAuthorizationTarget,
    ) -> Result<FileAuthorizationStamp, FileError> {
        match (&self.member, &self.catalog) {
            (Some(member), Some(catalog))
                if catalog.permits_directory_move_inheritance(
                    &member.snapshot, &server_target(target),
                ) => Ok(FileAuthorizationStamp { member_revision: member.revision }),
            _ => Err(FileError::Denied),
        }
    }
}
impl LocalFileAuthorizationPort for DesktopFileAuthorization {
    fn fenced_directory_binding_reconciliation(
        &self,
        actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify_actor(actor)?;
        let (shared, authorized_actor, identity) = if actor.is_local_owner() {
            let shared = self.shared_store(false)?;
            let owner = ServerAuthorizationActor::LocalOwner(shared.owner.clone());
            (shared, owner, None)
        } else {
            let (shared, context, member, device) = self.member_context(actor)?;
            (shared, ServerAuthorizationActor::SharedMember(context), Some((member, device)))
        };
        let manager = self.manager.lock().map_err(|_| FileError::Unavailable)?
            .upgrade().ok_or(FileError::Unavailable)?;
        let check_source = || {
            self.validate_scope()?;
            if manager.shared_source_binding()?.workspace_id.as_deref() != Some(shared.workspace_id.as_str()) {
                return Err(FileError::Denied);
            }
            self.validate_scope()
        };
        check_source()?;
        let result = shared.store.with_directory_reconciliation_effect(
            &shared.owner, &authorized_actor,
            identity.as_ref().map(|(member, device)| (member.as_str(), device.as_str())), now()?, || {
                check_source()?;
                let receipt = effect()?;
                check_source().map_err(|_| FileError::EffectUncertain)?;
                let projection = self.projection(&receipt.operation_id)?;
                Ok((receipt, Some(ServerPublishedRootsUpdate::Complete(projection))))
            },
        ).map_err(effect_error)?;
        check_source().map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_directory_publication_ack(
        &self,
        actor: &TrustedFileActor,
        ack: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        self.qualify_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let shared = self.shared_store(false)?;
        shared.store.with_file_directory_publication_ack(&shared.owner, now()?, |roots| {
            self.validate_scope()?;
            let roots: Vec<_> = roots.iter().map(|root| LocalFileDirectoryCatalogRoot {
                root_id: root.root_id.clone(), security_generation: root.security_generation,
                definition_version: root.definition_version, directory_anchors: root.directory_anchors.clone(),
            }).collect();
            ack(&roots)?;
            self.validate_scope()
        }).map_err(effect_error)?;
        self.validate_scope()
    }
    fn fenced_directory_catalog(
        &self,
        actor: &TrustedFileActor,
        read: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        self.qualify_actor(actor)?;
        let (shared, authorized_actor, identity) = if actor.is_local_owner() {
            let shared = self.shared_store(false)?;
            let owner = ServerAuthorizationActor::LocalOwner(shared.owner.clone());
            (shared, owner, None)
        } else {
            let (shared, context, member, device) = self.member_context(actor)?;
            (shared, ServerAuthorizationActor::SharedMember(context), Some((member, device)))
        };
        shared.store.with_file_directory_catalog(
            &authorized_actor,
            identity.as_ref().map(|(member, device)| (member.as_str(), device.as_str())),
            now()?,
            |roots| {
                self.validate_scope()?;
                let roots: Vec<_> = roots.iter().map(|root| LocalFileDirectoryCatalogRoot {
                    root_id: root.root_id.clone(), security_generation: root.security_generation,
                    definition_version: root.definition_version, directory_anchors: root.directory_anchors.clone(),
                }).collect();
                read(&roots)?;
                self.validate_scope()
            },
        ).map_err(effect_error)?;
        self.validate_scope()
    }
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        self.action_snapshot(actor)?
            .ok_or(FileError::Unavailable)?
            .authorize(target, action)
    }
    fn action_snapshot(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.qualify_actor(actor)?;
        let snapshot = if actor.is_local_owner() {
            NativeActionSnapshot {
                key: format!("local:{}", self.scope.epoch),
                member: None,
                catalog: None,
            }
        } else {
            let (shared, context, member, device) = self.member_context(actor)?;
            let (member, catalog) = shared
                .store
                .file_authorization_snapshot(&context, &member, &device, now()?)
                .map_err(authorization_error)?;
            self.validate_scope()?;
            let key = hex::encode(Sha256::digest(
                serde_json::to_vec(&(&self.scope.epoch, &member, &catalog))
                    .map_err(|_| FileError::StorageIntegrity)?,
            ));
            NativeActionSnapshot {
                key,
                member: Some(member),
                catalog: Some(catalog),
            }
        };
        Ok(Some(Arc::new(snapshot)))
    }
    fn fenced_effect(
        &self,
        actor: &TrustedFileActor,
        checks: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify_actor(actor)?;
        if actor.is_local_owner() {
            let result = effect()?;
            self.validate_scope()
                .map_err(|_| FileError::EffectUncertain)?;
            return Ok(result);
        }
        let (shared, context, member, device) = self.member_context(actor)?;
        let checks: Vec<_> = checks
            .iter()
            .map(|(target, action, stamp)| (server_target(target), *action, stamp.member_revision))
            .collect();
        let result = shared
            .store
            .with_file_effect(&context, &member, &device, &checks, now()?, || {
                self.validate_scope()?;
                let receipt = effect()?;
                self.validate_scope()
                    .map_err(|_| FileError::EffectUncertain)?;
                Ok(receipt)
            })
            .map_err(effect_error)?;
        self.validate_scope()
            .map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_directory_delete(
        &self,
        actor: &TrustedFileActor,
        source: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot)
            -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify_actor(actor)?;
        if actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let (shared, context, member, device) = self.member_context(actor)?;
        let manager = self
            .manager
            .lock()
            .map_err(|_| FileError::Unavailable)?
            .upgrade()
            .ok_or(FileError::Unavailable)?;
        let check_source = || {
            self.validate_scope()?;
            if manager.shared_source_binding()?.workspace_id.as_deref()
                != Some(shared.workspace_id.as_str())
            {
                return Err(FileError::Denied);
            }
            self.validate_scope()
        };
        check_source()?;
        let result = shared
            .store
            .with_directory_delete_effect(
                &context,
                &member,
                &device,
                &server_target(source),
                stamp.member_revision,
                now()?,
                |member, catalog| {
                    check_source()?;
                    let key = hex::encode(Sha256::digest(
                        serde_json::to_vec(&(&self.scope.epoch, member, catalog))
                            .map_err(|_| FileError::StorageIntegrity)?,
                    ));
                    let snapshot = NativeActionSnapshot {
                        key,
                        member: Some(member.clone()),
                        catalog: Some(catalog.clone()),
                    };
                    let receipt = effect(&snapshot)?;
                    check_source().map_err(|_| FileError::EffectUncertain)?;
                    Ok(receipt)
                },
            )
            .map_err(effect_error)?;
        check_source().map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_directory_move(
        &self,
        actor: &TrustedFileActor,
        source: &FileAuthorizationTarget,
        parent: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot)
            -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify_actor(actor)?;
        if actor.is_local_owner() { return Err(FileError::Denied); }
        let (shared, context, member, device) = self.member_context(actor)?;
        let manager = self.manager.lock().map_err(|_| FileError::Unavailable)?
            .upgrade().ok_or(FileError::Unavailable)?;
        let check_source = || {
            self.validate_scope()?;
            if manager.shared_source_binding()?.workspace_id.as_deref()
                != Some(shared.workspace_id.as_str())
            {
                return Err(FileError::Denied);
            }
            self.validate_scope()
        };
        check_source()?;
        let result = shared.store.with_directory_move_effect(
            &context, &member, &device, &server_target(source), &server_target(parent),
            stamp.member_revision, now()?, |member, catalog| {
                check_source()?;
                let key = hex::encode(Sha256::digest(
                    serde_json::to_vec(&(&self.scope.epoch, member, catalog))
                        .map_err(|_| FileError::StorageIntegrity)?,
                ));
                let snapshot = NativeActionSnapshot {
                    key, member: Some(member.clone()), catalog: Some(catalog.clone()),
                };
                let receipt = effect(&snapshot)?;
                check_source().map_err(|_| FileError::EffectUncertain)?;
                Ok(receipt)
            },
        ).map_err(effect_error)?;
        check_source().map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_root_change(
        &self,
        actor: &TrustedFileActor,
        affects_published_root: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        if !affects_published_root {
            let receipt = effect()?;
            self.validate_scope()
                .map_err(|_| FileError::EffectUncertain)?;
            return Ok(receipt);
        }
        let shared = self.shared_store(false)?;
        let result = shared
            .store
            .with_published_roots_effect(&shared.owner, now()?, || {
                self.validate_scope()?;
                let receipt = effect()?;
                self.validate_scope()
                    .map_err(|_| FileError::EffectUncertain)?;
                let projection = self.projection(&receipt.operation_id)?;
                Ok((receipt, Some(ServerPublishedRootsUpdate::Complete(projection))))
            })
            .map_err(effect_error)?;
        self.validate_scope()
            .map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_download_acceptance(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        expected_device_public_key: Option<&str>,
        accept: &mut dyn FnMut() -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        self.qualify_actor(actor)?;
        if actor.is_local_owner() {
            if expected_device_public_key.is_some() {
                return Err(FileError::Denied);
            }
            accept()?;
            return self.validate_scope().map_err(|_| FileError::EffectUncertain);
        }
        let (shared, context, member, device) = self.member_context(actor)?;
        shared.store.with_file_download_acceptance(
            &context, &member, &device, &server_target(target), stamp.member_revision,
            expected_device_public_key.ok_or(FileError::Denied)?, now()?, || {
                self.validate_scope()?;
                accept()?;
                self.validate_scope().map_err(|_| FileError::EffectUncertain)
            },
        ).map_err(effect_error)?;
        self.validate_scope().map_err(|_| FileError::EffectUncertain)
    }
    fn fenced_shared_source_attach(
        &self,
        actor: &TrustedFileActor,
        actual_workspace: &str,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify_actor(actor)?;
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let shared = self.shared_store(false)?;
        if actual_workspace != shared.workspace_id {
            return Err(FileError::Denied);
        }
        let result = shared
            .store
            .with_published_roots_effect(&shared.owner, now()?, || {
                self.validate_scope()?;
                let receipt = effect()?;
                self.validate_scope()
                    .map_err(|_| FileError::EffectUncertain)?;
                Ok((receipt, None))
            })
            .map_err(effect_error)?;
        self.validate_scope()
            .map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
}

fn owner_key(scope: &AuthenticatedInterconnectScope) -> String {
    format!(
        "{}:{}:{}",
        scope.native.owner_person_id,
        scope.native.personal_workspace_id,
        scope.profile.workspace_database_key()
    )
}
fn check_scope(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> Result<(), FileError> {
    crate::server_authorization_commands::check_local_scope(
        &app.state::<DesktopIdentityState>(),
        scope,
    )
    .map_err(runtime_error)
}
fn now() -> Result<u64, FileError> {
    crate::ipc::unix_time_ms()
        .map(|value| value.max(1))
        .map_err(runtime_error)
}
fn server_target(target: &FileAuthorizationTarget) -> ServerFileAuthorizationTarget {
    ServerFileAuthorizationTarget {
        root_id: target.root_id.clone(),
        root_security_generation: target.root_security_generation,
        definition_version: target.definition_version,
        directory_anchor: target.directory_anchor.clone(),
        ancestor_anchors: target.ancestor_anchors.clone(),
    }
}
fn authorization_error(error: ServerAuthorizationError) -> FileError {
    match error {
        ServerAuthorizationError::Denied => FileError::Denied,
        ServerAuthorizationError::Conflict | ServerAuthorizationError::IdempotencyConflict => {
            FileError::Conflict
        }
        ServerAuthorizationError::InvalidInput => FileError::InvalidRequest,
        ServerAuthorizationError::NotFound => FileError::NotFound,
        ServerAuthorizationError::LimitExceeded => FileError::LimitExceeded,
        ServerAuthorizationError::CorruptRecord => FileError::StorageIntegrity,
        ServerAuthorizationError::DatabaseFailure => FileError::StorageUnavailable,
        _ => FileError::Unavailable,
    }
}
fn effect_error(error: ServerAuthorizedEffectError<FileError>) -> FileError {
    match error {
        ServerAuthorizedEffectError::Authorization(error) => authorization_error(error),
        ServerAuthorizedEffectError::Effect(error) => error,
        ServerAuthorizedEffectError::EffectUncertain => FileError::EffectUncertain,
    }
}
fn runtime_error(code: &str) -> FileError {
    match code {
        "remote.request_context_changed" => FileError::StaleReference,
        "identity.authentication_required" => FileError::Denied,
        "server.runtime_material_unavailable"
        | "server.runtime_material_invalid"
        | "interconnect.runtime_unavailable" => FileError::Unavailable,
        _ => FileError::StorageUnavailable,
    }
}
