use super::*;

// Callers have already qualified this exact directory and its current A1 view.
// This projection must not reopen a root or resolve another Windows mapping.
pub(super) fn qualified_browse_root(
    actor: &TrustedFileActor,
    root: &RootBinding,
    entry: &BoundEntry,
    directory_ref: &str,
) -> Result<LocalFileRootView, FileError> {
    if !entry.snapshot.directory || entry.root_id != root.root_id
        || entry.generation != root.security_generation
        || (entry.path.is_empty() && entry.snapshot.identity != root.identity)
    {
        return Err(FileError::StaleReference);
    }
    Ok(LocalFileRootView {
        root_id: root.root_id.clone(),
        label: if actor.is_local_owner() { root.label.clone() } else { root.shared_name()? },
        kind: if root.network { LocalFileRootKind::ConnectedNetwork } else { LocalFileRootKind::LocalVolume },
        security_generation: root.security_generation,
        availability: LocalFileAvailability::Available,
        entry_ref: entry.path.is_empty().then(|| directory_ref.into()),
        supported_actions: root_capabilities(root.network),
    })
}

impl Registry {
    fn resolved_browse_root(&self, actor: &TrustedFileActor, root: &RootBinding,
        entry: &BoundEntry, directory_ref: &str, scope: &BrowseScope, now: u64)
        -> Result<Option<LocalFileRootView>, FileError> {
        self.check_browse_scope(&actor.binding(), scope, now)?;
        let bookmark = self.browse_views.get(&scope.view_ref)
            .and_then(|view| view.bookmark.as_ref().map(|(entry, _)| entry));
        if bookmark.is_none_or(|bookmark| !same_browse_entry(bookmark, entry)) {
            return Ok(None);
        }
        qualified_browse_root(actor, root, entry, directory_ref).map(Some)
    }
}

impl LocalFileManager {
    pub(in crate::domain) fn resolved_list_browse_root(
        &self,
        actor: &TrustedFileActor,
        root: &RootBinding,
        entry: &BoundEntry,
        directory_ref: &str,
        scope: Option<&BrowseScope>,
        now: u64,
    ) -> Result<Option<LocalFileRootView>, FileError> {
        let Some(scope) = scope else { return Ok(None); };
        self.registry.lock().map_err(|_| FileError::Unavailable)?
            .resolved_browse_root(actor, root, entry, directory_ref, scope, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> RootBinding {
        RootBinding {
            root_id: "bound-root".into(), label: "Owner drive".into(),
            host_path_utf16: "I:\\owner-secret".encode_utf16().collect(),
            trusted_source_utf16: "I:\\owner-secret".encode_utf16().collect(), network: false,
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
            security_generation: 7, definition_version: 2, published: true,
            shared_display_name: Some("Shared drive".into()), publication_epoch: 3,
            pending_publication: None, private_control: None, continuity: None,
            identity_quarantine: None, source_kind: crate::RootSourceKind::MappedDrive,
        }
    }
    fn entry(root: &RootBinding) -> BoundEntry {
        BoundEntry {
            root_id: root.root_id.clone(), generation: root.security_generation, path: Vec::new(),
            snapshot: StoredSnapshot { identity: root.identity, directory: true, length: 0,
                creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x10 },
            directory_bindings: BTreeMap::new(), root_publication: None,
        }
    }
    fn owner() -> TrustedFileActor {
        TrustedFileActor::LocalOwner { owner_id: "owner".into(), personal_workspace_id: "personal".into(), device_id: "device".into() }
    }
    fn member() -> TrustedFileActor {
        TrustedFileActor::ServerMember { workspace_id: "server".into(), session_id: "session".into(),
            member_id: "member".into(), device_id: "device".into(), connection_epoch: 1 }
    }

    #[test]
    fn actual_root_projection_keeps_bound_identity_generation_and_existing_capabilities() {
        let root = root();
        let result = qualified_browse_root(&owner(), &root, &entry(&root), "current-ref").unwrap();
        assert_eq!(result.root_id, root.root_id);
        assert_eq!(result.security_generation, 7);
        assert_eq!(result.kind, LocalFileRootKind::LocalVolume);
        assert_eq!(result.availability, LocalFileAvailability::Available);
        assert_eq!(result.entry_ref.as_deref(), Some("current-ref"));
        assert_eq!(result.supported_actions, root_capabilities(false));
        assert_eq!(result.label, "Owner drive");
        assert!(!serde_json::to_string(&result).unwrap().contains("owner-secret"));
    }

    #[test]
    fn child_bookmark_is_never_a_root_ref_and_mismatched_bindings_are_rejected() {
        let root = root();
        let mut child = entry(&root);
        child.path.push(BoundComponent { name: "child".encode_utf16().collect(),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [2; 16] }, creation_time: Some(4) });
        child.snapshot.identity = child.path[0].identity;
        child.snapshot.creation_time = 4;
        let result = qualified_browse_root(&owner(), &root, &child, "child-ref").unwrap();
        assert_eq!(result.root_id, root.root_id);
        assert_eq!(result.entry_ref, None);
        child.generation += 1;
        assert_eq!(qualified_browse_root(&owner(), &root, &child, "child-ref"), Err(FileError::StaleReference));
        child.generation = root.security_generation;
        child.root_id = "different-root".into();
        assert_eq!(qualified_browse_root(&owner(), &root, &child, "child-ref"), Err(FileError::StaleReference));
    }

    #[test]
    fn member_root_projection_uses_only_shared_label_and_existing_network_capabilities_not_grants() {
        let mut root = root();
        root.network = true;
        let result = qualified_browse_root(&member(), &root, &entry(&root), "root-ref").unwrap();
        assert_eq!(result.label, "Shared drive");
        assert_eq!(result.kind, LocalFileRootKind::ConnectedNetwork);
        assert_eq!(result.supported_actions, root_capabilities(true));
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("Owner drive"));
        assert!(!wire.contains("owner-secret"));
    }

    #[test]
    fn resolved_list_metadata_requires_the_live_current_bookmark_not_an_old_page_row() {
        let root = root();
        let original = entry(&root);
        let actor = owner();
        let scope = BrowseScope { view_ref: "a".repeat(64), page_generation: 1 };
        let mut registry = Registry::default();
        registry.browse_views.insert(scope.view_ref.clone(), BrowseState {
            actor: actor.binding(), generation: 1, expires: 100, read: None,
            bookmark: None, owner_directory: None, window: None,
        });
        assert_eq!(registry.resolved_browse_root(&actor, &root, &original, "current-ref", &scope, 10).unwrap(), None);
        registry.bookmark(&actor.binding(), &scope, original.clone(), "Current".into(), 10).unwrap();
        assert!(registry.resolved_browse_root(&actor, &root, &original, "current-ref", &scope, 10).unwrap().is_some());
        let mut drifted = original.clone();
        drifted.snapshot.creation_time += 1;
        assert_eq!(registry.resolved_browse_root(&actor, &root, &drifted, "old-ref", &scope, 10).unwrap(), None);
        assert_eq!(registry.resolved_browse_root(&member(), &root, &original, "current-ref", &scope, 10), Err(FileError::Denied));
        registry.browse_views.get_mut(&scope.view_ref).unwrap().generation += 1;
        assert_eq!(registry.resolved_browse_root(&actor, &root, &original, "current-ref", &scope, 10), Err(FileError::StaleReference));
    }
}
