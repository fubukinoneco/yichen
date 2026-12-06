use super::*;

impl Registry {
    fn fork_directory(
        &mut self,
        actor: &str,
        source: &BrowseScope,
        expected: &BoundEntry,
        view_id: String,
        entry_id: String,
        entry: BoundEntry,
        name: String,
        actions: Vec<ServerFileAction>,
        read: Option<LocalFileReadView>,
        directory: Option<OwnerBrowseLineage>,
        now: u64,
    ) -> Result<(LocalFileViewDirectory, Vec<BrowseState>), FileError> {
        self.check_browse_bookmark(actor, source, Some(expected), now)?;
        if !same_browse_entry(expected, &entry) {
            return Err(FileError::StaleReference);
        }
        if self.browse_views.contains_key(&view_id) || self.entries.contains_key(&entry_id) {
            return Err(FileError::Conflict);
        }
        if self.browse_views.values().filter(|view| view.expires > now).count() >= VIEW_LIMIT
            || self.entries.values().filter(|row| row.expires > now).count() >= REF_LIMIT
        {
            return Err(FileError::LimitExceeded);
        }
        let source_view = self.browse_views.get(&source.view_ref).ok_or(FileError::StaleReference)?;
        let window = source_view.window.clone();
        let expires = source_view.expires;
        let scope = BrowseScope { view_ref: view_id.clone(), page_generation: 1 };
        let response = LocalFileViewDirectory {
            view: scope.lease(),
            directory: LocalFileEntryView {
                entry_ref: entry_id.clone(), display_name: name.clone(),
                kind: LocalFileEntryKind::Directory, revision: object_revision(entry.snapshot),
                byte_length: None, allowed_actions: actions, mutation_actions: None, display_selector: None,
            },
            resolved_root: None,
        };
        // Commit the new scope only after source and both existing limits pass.
        // No source row, cursor, page generation, or read view is transferred.
        let closed = self.expire_file_windows(now);
        self.entries.retain(|_, row| row.expires > now);
        self.entries.insert(entry_id, EntryLease {
            actor: actor.into(), expires: now.saturating_add(REF_TTL_MS),
            entry: entry.clone(), scope: Some(scope),
        });
        self.browse_views.insert(view_id.clone(), BrowseState {
            actor: actor.into(), generation: 1, expires,
            read, bookmark: Some((entry, name)), owner_directory: directory, window: window.clone(),
        });
        if let Some(window) = window.and_then(|key| self.file_windows.get_mut(&key)) {
            window.active_view = Some(view_id);
        }
        Ok((response, closed))
    }
}

impl LocalFileManager {
    pub fn fork_browse_directory(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<LocalFileViewDirectory, FileError> {
        if actor.is_local_owner() { return self.fork_owner_browse_directory(actor, lease, now); }
        let (source, source_read) = self.browse_scope(actor, lease, now)?;
        let (original, name) = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), &source, now)?;
            registry.browse_views.get(&source.view_ref).and_then(|view| view.bookmark.clone())
                .ok_or(FileError::NotFound)?
        };
        let root = self.root(&original.root_id)?;
        self.check_published(actor, &root)?;
        self.check_directory_bindings(actor, &original)?;
        let cap = self.open_directory_for_view(actor, &root, &original, source_read.as_ref())?;
        let mut entry = original.clone();
        entry.snapshot = cap.snapshot()?.into();
        if entry.snapshot.identity != original.snapshot.identity
            || entry.snapshot.creation_time != original.snapshot.creation_time { return Err(FileError::StaleReference); }
        let target = self.target(&root, &entry);
        let snapshot = self.authorization.action_snapshot(actor)?;
        let actions = self.allowed_actions(snapshot.as_deref(), actor, &target, None)?;
        let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List)?;
        let view_id = token()?;
        let entry_id = token()?;
        let resolved_root = qualified_browse_root(actor, &root, &entry, &entry_id)?;
        let mutation_actions = if self.root_is_quarantined(&root)? { vec![] }
            else { mutation_support::actions(actor, &root, &entry) };
        let read = self.browse_read_view();
        let mut attempt = BrowseReadAttempt(read.clone());
        self.recheck_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
        let actions = available_actions(root.network, &actions);
        let (mut response, closed) = self.registry.lock().map_err(|_| FileError::Unavailable)?
            .fork_directory(&actor.binding(), &source, &original, view_id, entry_id, entry,
                name, actions, read, None, now)?;
        attempt.committed();
        for view in closed { if let Some(read) = view.read { read.close(); } }
        response.resolved_root = Some(resolved_root);
        response.directory.mutation_actions = Some(mutation_actions);
        self.attach_display_directory(actor, &response.view, &mut response.directory, now)?;
        Ok(response)
    }

    /// A separate owner view of the exact currently retained directory. The
    /// original page remains live; this never pins arbitrary historical refs.
    pub fn fork_owner_browse_directory(
        &self,
        actor: &TrustedFileActor,
        lease: &LocalFileViewLease,
        now: u64,
    ) -> Result<LocalFileViewDirectory, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let (source, source_read) = self.browse_scope(actor, lease, now)?;
        let (original, name) = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), &source, now)?;
            registry.browse_views.get(&source.view_ref).and_then(|view| view.bookmark.clone())
                .ok_or(FileError::NotFound)?
        };
        let root = self.root(&original.root_id)?;
        self.check_published(actor, &root)?;
        let (directory, actual) = self.owner_directory_for_browse(
            actor, &source, &root, &original, source_read.as_ref(), now,
        )?;
        let (directory, entry) = directory.refreshed(&root, &original, actual)?;
        let target = self.target(&root, &entry);
        let snapshot = self.authorization.action_snapshot(actor)?;
        let actions = self.allowed_actions(snapshot.as_deref(), actor, &target, None)?;
        if !actions.contains(&ServerFileAction::List) { return Err(FileError::Denied); }
        let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List)?;
        let read = self.browse_read_view();
        let mut attempt = BrowseReadAttempt(read.clone());
        let directory = directory.rebind(|cap| cap.with_read_view(read.as_ref()).map_err(Into::into))?;
        self.validate_owner_browse_lineage(actor, &source, Some(&original), &entry, &directory, read.as_ref(), now)?;
        self.recheck_snapshot(snapshot.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
        self.check_actor(actor)?;
        let view_id = token()?;
        let entry_id = token()?;
        let resolved_root = qualified_browse_root(actor, &root, &entry, &entry_id)?;
        let mutation_actions = if self.root_is_quarantined(&root)? { vec![] }
            else { mutation_support::actions(actor, &root, &entry) };
        let actions = available_actions(root.network, &actions);
        let (mut response, closed) = self.registry.lock().map_err(|_| FileError::Unavailable)?
            .fork_directory(&actor.binding(), &source, &original, view_id, entry_id, entry,
                name, actions, read, Some(directory), now)?;
        attempt.committed();
        for view in closed { if let Some(read) = view.read { read.close(); } }
        response.resolved_root = Some(resolved_root);
        response.directory.mutation_actions = Some(mutation_actions);
        self.attach_display_directory(actor, &response.view, &mut response.directory, now)?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(id: char) -> BrowseScope { BrowseScope { view_ref: id.to_string().repeat(64), page_generation: 1 } }
    fn directory() -> BoundEntry {
        BoundEntry {
            root_id: "root".into(), generation: 1, path: Vec::new(),
            snapshot: StoredSnapshot {
                identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
                directory: true, length: 0, creation_time: 1, last_write_time: 2,
                change_time: 3, attributes: 0x10,
            },
            directory_bindings: BTreeMap::new(), root_publication: None,
        }
    }
    fn registry(source: &BrowseScope) -> Registry {
        let mut registry = Registry::default();
        let entry = directory();
        registry.browse_views.insert(source.view_ref.clone(), BrowseState {
            actor: "owner".into(), generation: 1, expires: 100, read: None,
            bookmark: Some((entry.clone(), "current".into())), owner_directory: None, window: None,
        });
        registry.entries.insert("source-row".into(), EntryLease {
            actor: "owner".into(), expires: 90, entry, scope: Some(source.clone()),
        });
        registry
    }
    fn fork(registry: &mut Registry, source: &BrowseScope, actor: &str, expected: &BoundEntry)
        -> Result<(LocalFileViewDirectory, Vec<BrowseState>), FileError> {
        registry.fork_directory(actor, source, expected, scope('b').view_ref,
            "fork-row".into(), directory(), "current".into(), vec![ServerFileAction::List], None, None, 10)
    }

    #[test]
    fn fork_has_independent_scope_without_releasing_the_original_page() {
        let source = scope('a');
        let mut registry = registry(&source);
        let (response, closed) = fork(&mut registry, &source, "owner", &directory()).unwrap();
        assert!(closed.is_empty());
        let forked = BrowseScope::from_lease(&response.view).unwrap();
        assert_ne!(forked.view_ref, source.view_ref);
        assert_eq!(response.view.page_generation, 1);
        assert_eq!(registry.entries["source-row"].scope.as_ref(), Some(&source));
        assert_eq!(registry.entries["fork-row"].scope.as_ref(), Some(&forked));
        assert_eq!(registry.browse_views[&source.view_ref].generation, 1);
        registry.release_browse_scope(&source);
        registry.browse_views.remove(&source.view_ref);
        assert!(registry.check_browse_scope("owner", &forked, 10).is_ok());
        assert!(registry.entries.contains_key("fork-row"));
    }

    #[test]
    fn failed_fork_preserves_all_original_rows_and_rejects_foreign_or_retired_source() {
        let source = scope('a');
        let mut registry = registry(&source);
        assert!(matches!(fork(&mut registry, &source, "other", &directory()), Err(FileError::Denied)));
        let mut moved = directory(); moved.root_id = "other-root".into();
        assert!(matches!(fork(&mut registry, &source, "owner", &moved), Err(FileError::StaleReference)));
        let mut unknown_birth = directory(); unknown_birth.snapshot.creation_time = 0;
        assert!(matches!(fork(&mut registry, &source, "owner", &unknown_birth), Err(FileError::StaleReference)));
        let mut stale = source.clone(); stale.page_generation = 2;
        assert!(matches!(fork(&mut registry, &stale, "owner", &directory()), Err(FileError::StaleReference)));
        assert_eq!(registry.browse_views.len(), 1);
        assert_eq!(registry.entries.len(), 1);
        assert!(registry.entries.contains_key("source-row"));
        registry.browse_views.remove(&source.view_ref);
        assert!(matches!(fork(&mut registry, &source, "owner", &directory()), Err(FileError::StaleReference)));
        assert!(registry.entries.contains_key("source-row"));
    }

    #[test]
    fn fork_uses_the_original_limits_and_retires_only_expired_other_views() {
        let source = scope('a');
        let mut registry = registry(&source);
        for i in 1..VIEW_LIMIT {
            registry.browse_views.insert(format!("other-{i}"), BrowseState {
                actor: "owner".into(), generation: 1, expires: 100, read: None,
                bookmark: None, owner_directory: None, window: None,
            });
        }
        assert!(matches!(fork(&mut registry, &source, "owner", &directory()), Err(FileError::LimitExceeded)));
        assert!(registry.entries.contains_key("source-row"));
        registry.browse_views.get_mut("other-1").unwrap().expires = 10;
        let (_, closed) = fork(&mut registry, &source, "owner", &directory()).unwrap();
        assert_eq!(closed.len(), 1);
        assert_eq!(registry.browse_views.len(), VIEW_LIMIT);
        assert!(registry.browse_views.contains_key(&source.view_ref));
        assert!(registry.browse_views.contains_key("other-2"));
        assert!(!registry.browse_views.contains_key("other-1"));
    }
}
