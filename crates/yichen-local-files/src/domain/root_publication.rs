use super::*;
#[cfg(test)]
use crate::RootPublicationPending;
#[cfg(test)]
fn same_publication(original: &RootBinding, current: &RootBinding) -> bool {
    current.published && original.root_id == current.root_id
        && original.security_generation == current.security_generation
        && original.definition_version == current.definition_version
        && original.identity == current.identity && original.continuity == current.continuity
        && original.host_path_utf16 == current.host_path_utf16
        && original.trusted_source_utf16 == current.trusted_source_utf16
        && original.network == current.network
        && original.publication_epoch == current.publication_epoch
        && current.identity_quarantine.is_none()
}

#[cfg(test)]
fn update_publication(root: &mut RootBinding, request: &LocalFilePublishRootRequest, actor: &str)
    -> Result<(), FileError> {
    if root.security_generation != request.expected_generation || root.pending_publication.is_some() {
        return Err(FileError::Conflict);
    }
    if !root.published {
        root.publication_epoch = root.publication_epoch.checked_add(1)
            .filter(|epoch| *epoch <= i64::MAX as u64).ok_or(FileError::Conflict)?;
        root.published = true;
        root.pending_publication = Some(RootPublicationPending {
            actor_binding: actor.into(), operation_id: request.operation_id.clone(),
        });
    }
    root.shared_display_name = Some(request.shared_display_name.clone());
    Ok(())
}

impl LocalFileManager {
    /// Old commands remain typed so saved requests can be diagnosed. They no
    /// longer mutate the catalog; root ACLs use the same loc binding as children.
    pub fn publish_root(&self, actor: &TrustedFileActor, request: &LocalFilePublishRootRequest)
        -> Result<LocalFileRootPublicationReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        Err(FileError::Unavailable)
    }

    /// Historical receipt only. Old publications never edit the new catalog.
    pub fn lookup_root_publication(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<Option<LocalFileRootPublicationReceipt>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        let Some(intent) = self.store.load(&actor.task_owner(), operation)? else { return Ok(None); };
        let request: LocalFilePublishRootRequest = serde_json::from_value(intent.payload
            .get("root_publication").cloned().ok_or(FileError::InvalidRequest)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        request.validate().map_err(|_| FileError::StorageIntegrity)?;
        let effect = self.lookup_effect(actor, operation)?.ok_or(FileError::StorageIntegrity)?;
        let pending = self.root(&request.root_id)?.pending_publication.is_some_and(|pending|
            pending.actor_binding == intent.actor_binding && pending.operation_id == operation);
        let catalog_state = if effect.state == LocalFileEffectState::Applied && !pending {
            LocalFileDirectoryCatalogState::Retired
        } else { LocalFileDirectoryCatalogState::Pending };
        Ok(Some(LocalFileRootPublicationReceipt { effect, catalog_state, target: None }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> RootBinding {
        RootBinding { root_id: "root".into(), label: "I:\\".into(), host_path_utf16: vec![73],
            trusted_source_utf16: vec![73], network: false,
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] },
            security_generation: 7, definition_version: 9, published: false,
            shared_display_name: None, publication_epoch: 0, pending_publication: None,
            private_control: None, continuity: None, identity_quarantine: None,
            source_kind: crate::RootSourceKind::LegacySubtree }
    }
    fn request(operation: &str, name: &str) -> LocalFilePublishRootRequest {
        LocalFilePublishRootRequest { operation_id: operation.into(), root_id: "root".into(),
            expected_generation: 7, shared_display_name: name.into() }
    }
    #[test]
    fn new_publication_has_only_a_new_logical_epoch_and_original_pending_owner() {
        let mut root = root(); let original = root.clone();
        update_publication(&mut root, &request("root.publish", "Public"), "owner").unwrap();
        assert_eq!(root.security_generation, original.security_generation);
        assert_eq!(root.definition_version, original.definition_version);
        assert_eq!(root.identity, original.identity);
        assert_eq!(root.host_path_utf16, original.host_path_utf16);
        assert_eq!(root.publication_epoch, 1);
        assert_ne!(root.shared_anchor(), identity_anchor(root.identity));
        assert!(!root.shared_confirmed());
        assert_eq!(root.pending_publication, Some(RootPublicationPending {
            actor_binding: "owner".into(), operation_id: "root.publish".into() }));
        let pending = root.clone();
        assert_eq!(update_publication(&mut root, &request("other", "Name"), "other-owner"), Err(FileError::Conflict));
        assert_eq!(root, pending);
    }
    #[test]
    fn confirmed_name_edit_keeps_epoch_and_legacy_grants() {
        let mut root = root(); root.published = true;
        assert_eq!(root.shared_name().unwrap(), "共享目录");
        assert_ne!(root.shared_name().unwrap(), root.label);
        let anchor = root.shared_anchor(); let original = root.clone();
        update_publication(&mut root, &request("rename", "New public name"), "owner").unwrap();
        assert_eq!(root.shared_anchor(), anchor);
        assert_eq!(root.publication_epoch, 0);
        assert_eq!(root.security_generation, 7); assert_eq!(root.definition_version, 9);
        assert!(root.shared_confirmed()); assert!(same_publication(&original, &root));
    }
    #[test]
    fn retired_publication_epoch_does_not_reuse_the_old_target() {
        let mut root = root(); root.publication_epoch = 4;
        let old = root.shared_anchor();
        update_publication(&mut root, &request("republish", "Public"), "owner").unwrap();
        assert_eq!(root.publication_epoch, 5); assert_ne!(root.shared_anchor(), old);
        assert_eq!(root.security_generation, 7);
    }
    #[test]
    fn a_current_catalog_still_rejects_a_rule_for_the_unpublished_old_root_anchor() {
        use yichen_server::{ServerAuthorizationCatalog, ServerFileAuthorizationTarget, ServerFileRootDefinition};
        let mut root = root(); let old = root.shared_anchor();
        update_publication(&mut root, &request("publish", "Public"), "owner").unwrap();
        let current = root.shared_anchor();
        let catalog = ServerAuthorizationCatalog::new(vec![], vec![ServerFileRootDefinition {
            root_id: root.root_id.clone(), security_generation: root.security_generation, definition_version: root.definition_version,
            published: true, directory_anchors: [current.clone()].into() }]).unwrap();
        // Constructed stale snapshot evidence, not an accepted A1 write path.
        let policy = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![ServerFileAuthorizationRule {
            rule_id: "old-root".into(), root_id: root.root_id.clone(), root_security_generation: root.security_generation,
            directory_anchor: old, include_descendants: true, definition_version: root.definition_version,
            allow: vec![ServerFileAction::CreateFile], deny: vec![] }] };
        let target = ServerFileAuthorizationTarget { root_id: root.root_id, root_security_generation: root.security_generation,
            definition_version: root.definition_version, directory_anchor: current, ancestor_anchors: BTreeSet::new() };
        assert!(!catalog.permits_file(&policy, &target, ServerFileAction::CreateFile));
    }
    #[test]
    fn legacy_binding_defaults_and_remote_root_stamp_do_not_bind_child_or_owner() {
        let mut root = root(); root.published = true;
        let mut legacy = serde_json::to_value(&root).unwrap();
        for field in ["shared_display_name", "publication_epoch", "pending_publication"] {
            legacy.as_object_mut().unwrap().remove(field);
        }
        let mut root: RootBinding = serde_json::from_value(legacy).unwrap();
        assert_eq!(root.shared_anchor(), identity_anchor(root.identity));
        assert_eq!(root.shared_name().unwrap(), "共享目录");
        let remote = TrustedFileActor::ServerMember { workspace_id: "w".into(), session_id: "s".into(),
            member_id: "m".into(), device_id: "d".into(), connection_epoch: 1 };
        let owner = TrustedFileActor::LocalOwner { owner_id: "o".into(), personal_workspace_id: "p".into(), device_id: "d".into() };
        let entry = BoundEntry { root_id: root.root_id.clone(), generation: root.security_generation, path: vec![],
            snapshot: StoredSnapshot { identity: root.identity, directory: true, length: 0,
                creation_time: 1, last_write_time: 1, change_time: 1, attributes: 0x10 },
            directory_bindings: BTreeMap::new(), root_publication: Some(RootPublicationStamp::capture(&root).unwrap()) };
        let mut child = entry.clone(); child.root_publication = None;
        root.publication_epoch += 1;
        assert_eq!(publications::check_root_publication(&remote, &root, &entry), Err(FileError::StaleReference));
        assert_eq!(publications::check_root_publication(&remote, &root, &child), Ok(()));
        assert_eq!(publications::check_root_publication(&owner, &root, &entry), Ok(()));
        root.published = false;
        assert_eq!(publications::check_root_publication(&remote, &root, &entry), Err(FileError::StaleReference));
    }
}
