use super::*;
use std::sync::Weak;
use yichen_server::*;

pub struct RealAuthorization {
    pub store: Arc<PostgresServerAuthorizationStore>,
    pub owner: TrustedLocalOwnerContext,
    pub owner_person: String,
    pub workspace: String,
    pub member: String,
    pub device: String,
    pub source_live: AtomicBool,
    pub captures: AtomicUsize,
    pub revoke_after_capture: AtomicBool,
    pub manager: Mutex<Weak<LocalFileManager>>,
    pub grant: Mutex<ServerAuthorizationSnapshot>,
}
struct Actions {
    key: String,
    member: Option<ServerMemberAuthorization>,
    catalog: Option<ServerAuthorizationCatalog>,
}
fn target(t: &FileAuthorizationTarget) -> ServerFileAuthorizationTarget {
    ServerFileAuthorizationTarget {
        root_id: t.root_id.clone(),
        root_security_generation: t.root_security_generation,
        definition_version: t.definition_version,
        directory_anchor: t.directory_anchor.clone(),
        ancestor_anchors: t.ancestor_anchors.clone(),
    }
}
fn error(e: ServerAuthorizationError) -> FileError {
    match e {
        ServerAuthorizationError::Conflict => FileError::Conflict,
        ServerAuthorizationError::Denied => FileError::Denied,
        _ => FileError::Unavailable,
    }
}
fn effect_error(e: ServerAuthorizedEffectError<FileError>) -> FileError {
    match e {
        ServerAuthorizedEffectError::Authorization(e) => error(e),
        ServerAuthorizedEffectError::Effect(e) => e,
        ServerAuthorizedEffectError::EffectUncertain => FileError::EffectUncertain,
    }
}
impl LocalFileActionSnapshot for Actions {
    fn revision_key(&self) -> &str {
        &self.key
    }
    fn published_roots(&self) -> Option<Vec<LocalFileDirectoryCatalogRoot>> {
        self.catalog.as_ref().map(|catalog| {
            catalog
                .published_file_roots()
                .map(|root| LocalFileDirectoryCatalogRoot {
                    root_id: root.root_id.clone(),
                    security_generation: root.security_generation,
                    definition_version: root.definition_version,
                    directory_anchors: root.directory_anchors.clone(),
                })
                .collect()
        })
    }
    fn list_candidates(&self) -> Option<Vec<LocalFileDirectoryCatalogRoot>> {
        match (&self.member, &self.catalog) {
            (Some(member), Some(catalog)) => Some(catalog.list_file_candidates(&member.snapshot).into_iter()
                .map(|root| LocalFileDirectoryCatalogRoot { root_id: root.root_id,
                    security_generation: root.security_generation, definition_version: root.definition_version,
                    directory_anchors: root.directory_anchors }).collect()),
            (None, None) => None,
            _ => Some(Vec::new()),
        }
    }
    fn decision(&self, t: &FileAuthorizationTarget, action: ServerFileAction) -> Result<ServerFileActionDecision, FileError> {
        match (&self.member, &self.catalog) {
            (None, None) => Ok(ServerFileActionDecision::Allow),
            (Some(member), Some(catalog)) => Ok(catalog.file_decision(&member.snapshot, &target(t), action)),
            _ => Err(FileError::Denied),
        }
    }
    fn authorize(
        &self,
        t: &FileAuthorizationTarget,
        a: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        match (&self.member, &self.catalog) {
            (None, None) => Ok(FileAuthorizationStamp { member_revision: 0 }),
            (Some(m), Some(c)) if c.permits_file(&m.snapshot, &target(t), a) => {
                Ok(FileAuthorizationStamp {
                    member_revision: m.revision,
                })
            }
            _ => Err(FileError::Denied),
        }
    }
    fn authorize_directory_delete_inheritance(&self, t: &FileAuthorizationTarget)
        -> Result<FileAuthorizationStamp, FileError> {
        match (&self.member, &self.catalog) {
            (Some(member), Some(catalog)) if catalog.permits_directory_delete_inheritance(&member.snapshot, &target(t)) =>
                Ok(FileAuthorizationStamp { member_revision: member.revision }),
            _ => Err(FileError::Denied),
        }
    }
    fn authorize_directory_move_inheritance(&self, t: &FileAuthorizationTarget)
        -> Result<FileAuthorizationStamp, FileError> {
        match (&self.member, &self.catalog) {
            (Some(member), Some(catalog)) if catalog.permits_directory_move_inheritance(&member.snapshot, &target(t)) =>
                Ok(FileAuthorizationStamp { member_revision: member.revision }),
            _ => Err(FileError::Denied),
        }
    }
}
impl RealAuthorization {
    fn projection(&self, operation: &str) -> Result<Vec<ServerFileRootDefinition>, FileError> {
        let manager = self.manager.lock().map_err(|_| FileError::Unavailable)?.upgrade().ok_or(FileError::Unavailable)?;
        manager.root_authorization_projection_for_operation(&local_actor(self), operation)?.into_iter().map(|root|
            Ok(ServerFileRootDefinition { root_id: root.root_id, security_generation: root.security_generation,
                definition_version: root.definition_version, published: root.published,
                directory_anchors: root.directory_anchors })).collect()
    }
    fn qualify(&self, a: &TrustedFileActor) -> Result<(), FileError> {
        if !self.source_live.load(Ordering::Acquire) {
            return Err(FileError::Denied);
        }
        match a {
            TrustedFileActor::LocalOwner {
                owner_id,
                personal_workspace_id,
                ..
            } if owner_id == &self.owner_person && personal_workspace_id == "personal-fixture" => {
                Ok(())
            }
            TrustedFileActor::ServerMember {
                workspace_id,
                member_id,
                device_id,
                ..
            } if workspace_id == &self.workspace
                && member_id == &self.member
                && device_id == &self.device =>
            {
                Ok(())
            }
            _ => Err(FileError::Denied),
        }
    }
    fn context(&self, a: &TrustedFileActor) -> Result<SharedMemberContext, FileError> {
        self.qualify(a)?;
        let TrustedFileActor::ServerMember {
            workspace_id,
            session_id,
            ..
        } = a
        else {
            return Err(FileError::Denied);
        };
        SharedMemberContext::from_authenticated_session(workspace_id.clone(), session_id.clone())
            .map_err(error)
    }
    pub fn set_member_policy(&self, snapshot: ServerAuthorizationSnapshot, operation: &str) {
        let actor = ServerAuthorizationActor::LocalOwner(self.owner.clone());
        let old = self
            .store
            .load_member_authorization(&actor, &self.member, 100)
            .unwrap();
        self.store
            .write(
                &actor,
                &ServerAuthorizationWriteRequest {
                    operation_id: operation.into(),
                    trace_id: "worker.proof".into(),
                    mutation: ServerAuthorizationMutation::EditMember {
                        member_id: self.member.clone(),
                        expected_revision: old.revision,
                        snapshot,
                    },
                },
                100,
            )
            .unwrap();
    }
    pub fn permit_root(&self, root: &RootBinding) {
        let projection = self
            .manager
            .lock()
            .unwrap()
            .upgrade()
            .unwrap()
            .root_authorization_projection(&local_actor(self))
            .unwrap();
        let anchor = projection
            .iter()
            .find(|p| p.root_id == root.root_id)
            .unwrap()
            .directory_anchors.iter().next().expect("a real current loc binding").clone();
        let grant = ServerAuthorizationSnapshot {
            schema_version: 1,
            grants: vec![],
            file_rules: vec![ServerFileAuthorizationRule {
                rule_id: "root-rule".into(),
                root_id: root.root_id.clone(),
                root_security_generation: root.security_generation,
                directory_anchor: anchor,
                include_descendants: true,
                definition_version: root.definition_version,
                allow: vec![
                    ServerFileAction::List,
                    ServerFileAction::ReadPreview,
                    ServerFileAction::Download,
                    ServerFileAction::CreateFile,
                    ServerFileAction::Mkdir,
                    ServerFileAction::MoveRename,
                    ServerFileAction::Delete,
                ],
                deny: vec![],
            }],
        };
        self.set_member_policy(grant.clone(), "grant-file-root");
        *self.grant.lock().unwrap() = grant;
    }
}
impl LocalFileAuthorizationPort for RealAuthorization {
    fn fenced_directory_move(&self, actor: &TrustedFileActor, source: &FileAuthorizationTarget,
        parent: &FileAuthorizationTarget, stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        let context = self.context(actor)?;
        self.store.with_directory_move_effect(&context, &self.member, &self.device,
            &target(source), &target(parent), stamp.member_revision, 100, |member, catalog| {
                self.qualify(actor)?;
                let snapshot = Actions {
                    key: sha(&serde_json::to_vec(&(member, catalog)).unwrap()),
                    member: Some(member.clone()), catalog: Some(catalog.clone()),
                };
                let receipt = effect(&snapshot)?;
                self.qualify(actor).map_err(|_| FileError::EffectUncertain)?;
                Ok(receipt)
            }).map_err(effect_error)
    }
    fn authorize(
        &self,
        a: &TrustedFileActor,
        t: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        self.action_snapshot(a)?
            .ok_or(FileError::Unavailable)?
            .authorize(t, action)
    }
    fn action_snapshot(
        &self,
        a: &TrustedFileActor,
    ) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.qualify(a)?;
        self.captures.fetch_add(1, Ordering::SeqCst);
        let actions = if a.is_local_owner() {
            Actions {
                key: "fixture-current-source:1".into(),
                member: None,
                catalog: None,
            }
        } else {
            let context = self.context(a)?;
            let (member, catalog) = self
                .store
                .file_authorization_snapshot(&context, &self.member, &self.device, 100)
                .map_err(error)?;
            let key = sha(&serde_json::to_vec(&(&member, &catalog)).unwrap());
            if self.revoke_after_capture.swap(false, Ordering::SeqCst) {
                self.set_member_policy(ServerAuthorizationSnapshot::default(), "terminal-revoke");
            }
            Actions {
                key,
                member: Some(member),
                catalog: Some(catalog),
            }
        };
        Ok(Some(Arc::new(actions)))
    }
    fn fenced_effect(
        &self,
        a: &TrustedFileActor,
        checks: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify(a)?;
        if a.is_local_owner() {
            let r = effect()?;
            self.qualify(a).map_err(|_| FileError::EffectUncertain)?;
            return Ok(r);
        }
        let checks: Vec<_> = checks
            .iter()
            .map(|(t, a, s)| (target(t), *a, s.member_revision))
            .collect();
        self.store
            .with_file_effect(
                &self.context(a)?,
                &self.member,
                &self.device,
                &checks,
                100,
                || {
                    self.qualify(a)?;
                    let r = effect()?;
                    self.qualify(a).map_err(|_| FileError::EffectUncertain)?;
                    Ok(r)
                },
            )
            .map_err(effect_error)
    }
    fn fenced_directory_delete(&self, a: &TrustedFileActor, source: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify(a)?;
        if a.is_local_owner() { return Err(FileError::Denied); }
        let manager = self.manager.lock().map_err(|_| FileError::Unavailable)?.upgrade()
            .ok_or(FileError::Unavailable)?;
        let check = || {
            self.qualify(a)?;
            if manager.shared_source_binding()?.workspace_id.as_deref() != Some(self.workspace.as_str()) {
                return Err(FileError::Denied);
            }
            Ok(())
        };
        check()?;
        let result = self.store.with_directory_delete_effect(&self.context(a)?, &self.member, &self.device,
            &target(source), stamp.member_revision, 100, |member, catalog| {
                check()?;
                let snapshot = Actions { key: sha(&serde_json::to_vec(&(member, catalog))
                    .map_err(|_| FileError::StorageIntegrity)?), member: Some(member.clone()), catalog: Some(catalog.clone()) };
                let receipt = effect(&snapshot)?;
                check().map_err(|_| FileError::EffectUncertain)?;
                Ok(receipt)
            }).map_err(effect_error)?;
        check().map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_root_change(
        &self,
        a: &TrustedFileActor,
        published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify(a)?;
        if !a.is_local_owner() {
            return Err(FileError::Denied);
        }
        if !published {
            let receipt = effect()?;
            self.qualify(a).map_err(|_| FileError::EffectUncertain)?;
            return Ok(receipt);
        }
        self.store
            .with_published_roots_effect(&self.owner, 100, || {
                let r = effect()?;
                self.qualify(a).map_err(|_| FileError::EffectUncertain)?;
                let roots = self.projection(&r.operation_id)?;
                Ok((
                    r,
                    Some(yichen_server::ServerPublishedRootsUpdate::Complete(roots)),
                ))
            })
            .map_err(effect_error)
    }
    fn fenced_directory_binding_reconciliation(&self, a: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify(a)?;
        let actor = if a.is_local_owner() { ServerAuthorizationActor::LocalOwner(self.owner.clone()) }
            else { ServerAuthorizationActor::SharedMember(self.context(a)?) };
        let identity = (!a.is_local_owner()).then_some((self.member.as_str(), self.device.as_str()));
        let manager = self.manager.lock().map_err(|_| FileError::Unavailable)?.upgrade().ok_or(FileError::Unavailable)?;
        let check = || {
            self.qualify(a)?;
            if manager.shared_source_binding()?.workspace_id.as_deref() != Some(self.workspace.as_str()) {
                return Err(FileError::Denied);
            }
            Ok(())
        };
        check()?;
        let result = self.store.with_directory_reconciliation_effect(&self.owner, &actor, identity, 100, || {
            check()?;
            let receipt = effect()?;
            check().map_err(|_| FileError::EffectUncertain)?;
            let roots = self.projection(&receipt.operation_id)?;
            Ok((receipt, Some(ServerPublishedRootsUpdate::Complete(roots))))
        }).map_err(effect_error)?;
        check().map_err(|_| FileError::EffectUncertain)?;
        Ok(result)
    }
    fn fenced_directory_publication_ack(&self, a: &TrustedFileActor,
        ack: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.qualify(a)?;
        if !a.is_local_owner() { return Err(FileError::Denied); }
        self.store.with_file_directory_publication_ack(&self.owner, 100, |roots| {
            self.qualify(a)?;
            let roots: Vec<_> = roots.iter().map(|root| LocalFileDirectoryCatalogRoot { root_id: root.root_id.clone(),
                security_generation: root.security_generation, definition_version: root.definition_version,
                directory_anchors: root.directory_anchors.clone() }).collect();
            ack(&roots)?;
            self.qualify(a)
        }).map_err(effect_error)
    }
    fn fenced_directory_catalog(&self, a: &TrustedFileActor,
        read: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.qualify(a)?;
        let actor = if a.is_local_owner() { ServerAuthorizationActor::LocalOwner(self.owner.clone()) }
            else { ServerAuthorizationActor::SharedMember(self.context(a)?) };
        let identity = (!a.is_local_owner()).then_some((self.member.as_str(), self.device.as_str()));
        self.store.with_file_directory_catalog(&actor, identity, 100, |roots| {
            self.qualify(a)?;
            let roots: Vec<_> = roots.iter().map(|root| LocalFileDirectoryCatalogRoot { root_id: root.root_id.clone(),
                security_generation: root.security_generation, definition_version: root.definition_version,
                directory_anchors: root.directory_anchors.clone() }).collect();
            read(&roots)?;
            self.qualify(a)
        }).map_err(effect_error)
    }
    fn fenced_download_acceptance(
        &self,
        a: &TrustedFileActor,
        t: &FileAuthorizationTarget,
        s: FileAuthorizationStamp,
        key: Option<&str>,
        accept: &mut dyn FnMut() -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        self.qualify(a)?;
        if a.is_local_owner() {
            if key.is_some() {
                return Err(FileError::Denied);
            }
            return accept();
        }
        self.store
            .with_file_download_acceptance(
                &self.context(a)?,
                &self.member,
                &self.device,
                &target(t),
                s.member_revision,
                key.ok_or(FileError::Denied)?,
                100,
                || {
                    self.qualify(a)?;
                    accept()?;
                    self.qualify(a).map_err(|_| FileError::EffectUncertain)
                },
            )
            .map_err(effect_error)
    }
    fn fenced_shared_source_attach(
        &self,
        actor: &TrustedFileActor,
        actual_workspace: &str,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        let check_source = || {
            self.qualify(actor)?;
            if actor != &local_actor(self) || actual_workspace != self.workspace.as_str() {
                return Err(FileError::Denied);
            }
            Ok(())
        };
        check_source()?;
        let receipt = self.store.with_published_roots_effect(&self.owner, 100, || {
            check_source()?;
            let receipt = effect()?;
            check_source().map_err(|_| FileError::EffectUncertain)?;
            Ok((receipt, None))
        }).map_err(effect_error)?;
        check_source().map_err(|_| FileError::EffectUncertain)?;
        Ok(receipt)
    }
}
