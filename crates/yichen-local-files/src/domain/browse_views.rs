use super::*;

#[path = "owner_browse_location.rs"]
mod owner_browse_location;
#[path = "browse_fork.rs"]
mod browse_fork;
#[path = "browse_resolved_root.rs"]
mod browse_resolved_root;
use browse_resolved_root::qualified_browse_root;
#[path = "file_windows.rs"]
mod file_windows;
pub(super) use file_windows::FileWindow;
#[path = "browse_shortcuts.rs"]
mod browse_shortcuts;

const VIEW_LIMIT: usize = 64;
const VIEW_TTL_MS: u64 = 30 * 60 * 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BrowseScope {
    pub view_ref: String,
    pub page_generation: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn directory() -> BoundEntry {
        BoundEntry { root_id: "root".into(), generation: 1, path: Vec::new(),
            snapshot: StoredSnapshot { identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
                directory: true, length: 0, creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x10 },
            directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn scope(id: char) -> BrowseScope { BrowseScope { view_ref: id.to_string().repeat(64), page_generation: 1 } }
    fn view(actor: &str) -> BrowseState { BrowseState { actor: actor.into(), generation: 1, expires: 100, read: None, bookmark: None, owner_directory: None, window: None } }
    fn row(actor: &str, scope: &BrowseScope) -> EntryLease {
        EntryLease { actor: actor.into(), expires: 90, entry: directory(), scope: Some(scope.clone()) }
    }
    #[test]
    fn approved_lifecycle_view_release_atomic_replacement_and_late_reply() {
        let a = scope('a'); let b = scope('b');
        let mut registry = Registry::default();
        registry.browse_views.insert(a.view_ref.clone(), view("session-a"));
        registry.browse_views.insert(b.view_ref.clone(), view("session-a"));
        assert_eq!(registry.check_browse_scope("different-session", &a, 10), Err(FileError::Denied));
        registry.entries.insert("own".into(), row("session-a", &a));
        registry.entries.insert("other".into(), row("session-a", &b));
        let accepted_proof = registry.entries["own"].entry.clone();
        let (replacement, _, _) = registry.replace_directory("session-a", &a, "next".into(), directory(),
            "root".into(), vec![ServerFileAction::List], None, None, 10).unwrap();
        assert_eq!(replacement.view.page_generation, 2);
        assert!(!registry.entries.contains_key("own")); assert!(registry.entries.contains_key("other"));
        assert_eq!(accepted_proof, directory());
        assert_eq!(registry.issue_batch(vec![("late".into(), row("session-a", &a))], None, 10), Err(FileError::StaleReference));
        let next = BrowseScope::from_lease(&replacement.view).unwrap();
        for i in 0..REF_LIMIT - 2 { registry.entries.insert(format!("other-{i}"), row("session-a", &b)); }
        let c = scope('c');
        registry.browse_views.insert(c.view_ref.clone(), view("session-a"));
        assert!(matches!(registry.replace_directory("session-a", &c, "over-limit".into(), directory(),
            "root".into(), vec![], None, None, 10), Err(FileError::LimitExceeded)));
        assert_eq!(registry.browse_views[&c.view_ref].generation, 1);
        assert_eq!(registry.browse_views[&next.view_ref].generation, 2);
        assert!(registry.entries.contains_key("next"));
        registry.browse_views.remove(&c.view_ref);
        registry.release_browse_scope(&next); registry.browse_views.remove(&next.view_ref);
        assert_eq!(registry.issue_batch(vec![("after-close".into(), row("session-a", &next))], None, 10), Err(FileError::StaleReference));
        assert!(registry.entries.values().all(|row| row.scope.as_ref() == Some(&b)));
        assert!(registry.check_browse_scope("session-a", &b, 99).is_ok());
        assert_eq!(registry.check_browse_scope("session-a", &b, 100), Err(FileError::StaleReference));
    }
    #[test]
    fn owner_browse_bookmark_cas_rejects_root_and_raw_birth_drift_without_other_view_loss() {
        let a = scope('a'); let b = scope('b');
        let mut registry = Registry::default();
        registry.browse_views.insert(a.view_ref.clone(), view("session-a"));
        registry.browse_views.insert(b.view_ref.clone(), view("session-a"));
        let original = directory();
        registry.bookmark("session-a", &a, original.clone(), "root".into(), 10).unwrap();
        registry.bookmark("session-a", &b, original.clone(), "root".into(), 10).unwrap();
        registry.entries.insert("other".into(), row("session-a", &b));
        assert_eq!(registry.check_browse_bookmark("session-a", &a, Some(&original), 10), Ok(()));
        assert_eq!(registry.check_browse_bookmark("session-a", &a, None, 10), Err(FileError::StaleReference));
        let mut changed = original.clone();
        changed.snapshot.creation_time = 0;
        registry.bookmark("session-a", &a, changed.clone(), "root".into(), 10).unwrap();
        assert_eq!(registry.check_browse_bookmark("session-a", &a, Some(&original), 10), Err(FileError::StaleReference));
        assert_eq!(registry.check_browse_bookmark("session-a", &a, Some(&changed), 10), Ok(()));
        let mut changed_root = changed.clone();
        changed_root.root_id = "other-root".into();
        registry.bookmark("session-a", &a, changed_root.clone(), "other-root".into(), 10).unwrap();
        assert_eq!(registry.check_browse_bookmark("session-a", &a, Some(&changed), 10), Err(FileError::StaleReference));
        assert_eq!(registry.check_browse_bookmark("session-a", &b, Some(&original), 10), Ok(()));
        assert_eq!(registry.check_browse_bookmark("foreign", &b, Some(&original), 10), Err(FileError::Denied));
        assert_eq!(registry.entries["other"].scope.as_ref(), Some(&b));
        registry.release_browse_scope(&a);
        registry.browse_views.remove(&a.view_ref);
        assert_eq!(registry.check_browse_bookmark("session-a", &a, Some(&changed_root), 10), Err(FileError::StaleReference));
        assert_eq!(registry.check_browse_bookmark("session-a", &b, Some(&original), 10), Ok(()));
    }
}
impl BrowseScope {
    pub(super) fn from_lease(lease: &LocalFileViewLease) -> Result<Self, FileError> {
        lease.validate().map_err(|_| FileError::InvalidRequest)?;
        Ok(Self { view_ref: lease.view_ref.clone(), page_generation: lease.page_generation })
    }
    pub(super) fn lease(&self) -> LocalFileViewLease {
        LocalFileViewLease { view_ref: self.view_ref.clone(), page_generation: self.page_generation }
    }
}

pub(super) struct BrowseState {
    actor: String,
    generation: u64,
    expires: u64,
    read: Option<LocalFileReadView>,
    bookmark: Option<(BoundEntry, String)>,
    owner_directory: Option<OwnerBrowseLineage>,
    window: Option<String>,
}

pub(super) struct BrowseDirectoryReplacement {
    pub expected_bookmark: Option<BoundEntry>,
    pub directory: OwnerBrowseLineage,
}

fn same_browse_entry(expected: &BoundEntry, actual: &BoundEntry) -> bool {
    expected.root_id == actual.root_id && expected.generation == actual.generation
        && expected.path == actual.path && expected.snapshot.directory && actual.snapshot.directory
        && expected.snapshot.identity == actual.snapshot.identity
        && expected.snapshot.creation_time == actual.snapshot.creation_time
}

struct BrowseReadAttempt(Option<LocalFileReadView>);
impl BrowseReadAttempt {
    fn committed(&mut self) { self.0 = None; }
}
impl Drop for BrowseReadAttempt {
    fn drop(&mut self) { if let Some(read) = &self.0 { read.close(); } }
}

impl Registry {
    pub(super) fn display_bookmark_name(&self, actor: &str, scope: &BrowseScope, now: u64) -> Result<String, FileError> {
        self.check_browse_scope(actor, scope, now)?;
        self.browse_views.get(&scope.view_ref).and_then(|state| state.bookmark.as_ref().map(|(_, name)| name.clone()))
            .ok_or(FileError::StaleReference)
    }
    #[cfg(test)]
    pub(super) fn install_display_test_view(&mut self, actor: &str, scope: &BrowseScope, entry: BoundEntry) {
        self.browse_views.insert(scope.view_ref.clone(), BrowseState { actor: actor.into(),
            generation: scope.page_generation, expires: u64::MAX, read: None,
            bookmark: Some((entry, "directory".into())), owner_directory: None, window: None });
    }
    pub(super) fn check_browse_scope(&self, actor: &str, scope: &BrowseScope, now: u64) -> Result<(), FileError> {
        let view = self.browse_views.get(&scope.view_ref).ok_or(FileError::StaleReference)?;
        if view.actor != actor { return Err(FileError::Denied); }
        if view.generation != scope.page_generation || view.expires <= now
            || view.read.as_ref().is_some_and(LocalFileReadView::is_closed) { return Err(FileError::StaleReference); }
        Ok(())
    }
    fn release_browse_scope(&mut self, scope: &BrowseScope) {
        self.entries.retain(|_, row| row.scope.as_ref() != Some(scope));
        self.cursors.retain(|_, row| row.scope.as_ref() != Some(scope));
        self.root_choices.retain(|_, row| row.scope.as_ref() != Some(scope));
        self.release_display_scope(scope);
    }
    pub(super) fn bookmark(&mut self, actor: &str, scope: &BrowseScope, entry: BoundEntry, name: String, now: u64)
        -> Result<Option<OwnerBrowseLineage>, FileError> {
        self.check_browse_scope(actor, scope, now)?;
        if !entry.snapshot.directory { return Err(FileError::Denied); }
        let state = self.browse_views.get_mut(&scope.view_ref).ok_or(FileError::StaleReference)?;
        state.bookmark = Some((entry, name));
        Ok(state.owner_directory.take())
    }
    pub(super) fn check_browse_bookmark(&self, actor: &str, scope: &BrowseScope,
        expected: Option<&BoundEntry>, now: u64) -> Result<(), FileError> {
        self.check_browse_scope(actor, scope, now)?;
        let actual = self.browse_views.get(&scope.view_ref).and_then(|state| state.bookmark.as_ref().map(|(entry, _)| entry));
        match (expected, actual) {
            (None, None) => Ok(()),
            (Some(expected), Some(actual)) if same_browse_entry(expected, actual) => Ok(()),
            _ => Err(FileError::StaleReference),
        }
    }
    pub(super) fn install_owner_directory(&mut self, install: OwnerBrowseInstall) -> Option<OwnerBrowseLineage> {
        let state = self.browse_views.get_mut(&install.scope.view_ref).expect("preflight checked live owner browse scope");
        if let Some(bookmark) = install.bookmark { state.bookmark = Some(bookmark); }
        std::mem::replace(&mut state.owner_directory, Some(install.directory))
    }
    fn replace_directory(&mut self, actor: &str, scope: &BrowseScope, id: String,
        entry: BoundEntry, name: String, actions: Vec<ServerFileAction>, read: Option<LocalFileReadView>,
        owner: Option<BrowseDirectoryReplacement>, now: u64)
        -> Result<(LocalFileViewDirectory, Option<LocalFileReadView>, Option<OwnerBrowseLineage>), FileError> {
        self.check_browse_scope(actor, scope, now)?;
        if let Some(owner) = &owner { self.check_browse_bookmark(actor, scope, owner.expected_bookmark.as_ref(), now)?; }
        if !entry.snapshot.directory { return Err(FileError::Denied); }
        let generation = scope.page_generation.checked_add(1).ok_or(FileError::LimitExceeded)?;
        // Preflight before replacing any page. Another live view is never
        // evicted, and failure retains the current view's generation and rows.
        if self.entries.values().filter(|row| row.expires > now && row.scope.as_ref() != Some(scope)).count() >= REF_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        if self.entries.contains_key(&id) { return Err(FileError::Unavailable); }
        let next = BrowseScope { view_ref: scope.view_ref.clone(), page_generation: generation };
        let directory = LocalFileEntryView { entry_ref: id.clone(), display_name: name.clone(),
            kind: LocalFileEntryKind::Directory, revision: object_revision(entry.snapshot),
            byte_length: None, allowed_actions: actions, mutation_actions: None, display_selector: None };
        self.release_browse_scope(scope);
        self.entries.retain(|_, row| row.expires > now);
        self.entries.insert(id, EntryLease { actor: actor.into(), expires: now.saturating_add(REF_TTL_MS),
            entry: entry.clone(), scope: Some(next.clone()) });
        let state = self.browse_views.get_mut(&scope.view_ref).expect("checked live browse scope");
        state.generation = generation;
        state.bookmark = Some((entry, name));
        let old_read = std::mem::replace(&mut state.read, read);
        let old_directory = std::mem::replace(&mut state.owner_directory, owner.map(|owner| owner.directory));
        Ok((LocalFileViewDirectory { view: next.lease(), directory, resolved_root: None }, old_read, old_directory))
    }
}

impl LocalFileManager {
    /// Backend randomness and the actual qualified actor define a view. A UI
    /// window ID is never trusted as ownership of refs issued to another view.
    pub fn open_browse_view(&self, actor: &TrustedFileActor, now: u64) -> Result<LocalFileViewLease, FileError> {
        self.open_file_window(actor, None, now)
    }
    fn browse_read_view(&self) -> Option<LocalFileReadView> {
        match &self.native { NativeBackend::Worker(worker) => Some(worker.open_view()), NativeBackend::InProcess => None }
    }
    pub(super) fn browse_scope(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<(BrowseScope, Option<LocalFileReadView>), FileError> {
        self.check_actor(actor)?;
        let scope = BrowseScope::from_lease(lease)?;
        self.observe_file_display(actor, now)?;
        let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        registry.check_browse_scope(&actor.binding(), &scope, now)?;
        let state = registry.browse_views.get_mut(&scope.view_ref).ok_or(FileError::StaleReference)?;
        if state.window.is_none() { state.expires = now.saturating_add(VIEW_TTL_MS); }
        Ok((scope, state.read.clone()))
    }
    pub fn validate_browse_view(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<(), FileError> { self.browse_scope(actor, lease, now).map(|_| ()) }

    /// Same-lock page replacement releases only this generation's browse rows.
    /// Accepted file intents and held-transfer/checkpoint proofs are independent.
    pub fn replace_browse_page(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<LocalFileViewLease, FileError> {
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        let next = scope.page_generation.checked_add(1).ok_or(FileError::LimitExceeded)?;
        let new_read = self.browse_read_view();
        let mut attempt = BrowseReadAttempt(new_read.clone());
        let (bookmark, directory) = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), &scope, now)?;
            let state = registry.browse_views.get(&scope.view_ref).ok_or(FileError::StaleReference)?;
            (state.bookmark.as_ref().map(|(entry, _)| entry.clone()), state.owner_directory.clone())
        };
        let directory = directory.as_ref().map(|directory|
            directory.rebind(|cap| cap.with_read_view(new_read.as_ref()).map_err(Into::into))).transpose()?;
        let (old_read, old_directory) = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_bookmark(&actor.binding(), &scope, bookmark.as_ref(), now)?;
            registry.release_browse_scope(&scope);
            let state = registry.browse_views.get_mut(&scope.view_ref).ok_or(FileError::StaleReference)?;
            state.generation = next;
            (std::mem::replace(&mut state.read, new_read), std::mem::replace(&mut state.owner_directory, directory))
        };
        attempt.committed();
        if let Some(read) = old_read { read.close(); }
        drop(old_directory);
        Ok(BrowseScope { view_ref: scope.view_ref, page_generation: next }.lease())
    }
    pub fn close_browse_view(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<(), FileError> {
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        let removed = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), &scope, now)?;
            registry.remove_file_view(&scope.view_ref).ok_or(FileError::StaleReference)?
        };
        if let Some(read) = removed.read { read.close(); }
        Ok(())
    }
    pub(super) fn resolve_browse_entry(&self, actor: &TrustedFileActor, id: &str, scope: &BrowseScope, now: u64)
        -> Result<BoundEntry, FileError> {
        {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), scope, now)?;
            if registry.entries.get(id).ok_or(FileError::Denied)?.scope.as_ref() != Some(scope) { return Err(FileError::Denied); }
        }
        self.resolve(actor, id, now)
    }
    pub(super) fn owner_browse_state(&self, actor: &TrustedFileActor, scope: &BrowseScope, now: u64)
        -> Result<(Option<BoundEntry>, Option<OwnerBrowseLineage>, Option<LocalFileReadView>), FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        registry.check_browse_scope(&actor.binding(), scope, now)?;
        let state = registry.browse_views.get(&scope.view_ref).ok_or(FileError::StaleReference)?;
        Ok((state.bookmark.as_ref().map(|(entry, _)| entry.clone()), state.owner_directory.clone(), state.read.clone()))
    }
    pub(super) fn capture_owner_browse_lineage(&self, actor: &TrustedFileActor, root: &RootBinding,
        entry: &BoundEntry, read: Option<&LocalFileReadView>) -> Result<OwnerBrowseLineage, FileError> {
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        if entry.path.iter().any(|component| component.creation_time.is_none_or(|birth| birth <= 0))
            || (matches!(&self.native, NativeBackend::Worker(_)) && read.is_none()) {
            return Err(FileError::StaleReference);
        }
        let mut opened = Vec::new();
        self.open_directory_checked(actor, root, entry, read, false, DirectoryChecks::PathBindings, Some(&mut opened))?;
        OwnerBrowseLineage::from_strict_open(actor, root, entry, opened)
    }
    pub(super) fn validate_owner_browse_lineage(&self, actor: &TrustedFileActor, scope: &BrowseScope,
        expected_bookmark: Option<&BoundEntry>, entry: &BoundEntry, directory: &OwnerBrowseLineage,
        read: Option<&LocalFileReadView>, now: u64) -> Result<StoredSnapshot, FileError> {
        self.validate_owner_browse_lineage_location(actor, scope, expected_bookmark, entry, directory, read, now)
    }
    pub(super) fn owner_directory_for_browse(&self, actor: &TrustedFileActor, scope: &BrowseScope,
        root: &RootBinding, entry: &BoundEntry, read: Option<&LocalFileReadView>, now: u64)
        -> Result<(OwnerBrowseLineage, StoredSnapshot), FileError> {
        let (bookmark, directory, _) = self.owner_browse_state(actor, scope, now)?;
        if bookmark.as_ref().is_none_or(|bookmark| !same_browse_entry(bookmark, entry)) {
            return Err(FileError::StaleReference);
        }
        let directory = match directory {
            Some(directory) => directory,
            None => self.capture_owner_browse_lineage(actor, root, entry, read)?,
        };
        let actual = self.validate_owner_browse_lineage(actor, scope, Some(entry), entry, &directory, read, now)?;
        Ok((directory, actual))
    }
    pub fn discover_roots_in_browse_view(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<Vec<LocalFileRootView>, FileError> {
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        self.discover_root_views_scoped(actor, now, Some(&scope))
    }
    pub fn enter_choice_in_browse_view(&self, actor: &TrustedFileActor, choice: &str, lease: &LocalFileViewLease, now: u64)
        -> Result<LocalFileEntryView, FileError> {
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        self.enter_discovered_root_resolving_scoped(actor, choice, now, Some(&scope),
            |drive| self.native.resolve_drive(drive, read.as_ref()).map_err(Into::into))
    }
    pub fn enter_published_entry_in_browse_view(&self, actor: &TrustedFileActor, selector: &LocalFilePublishedEntrySelector,
        lease: &LocalFileViewLease, now: u64) -> Result<LocalFileEntryView, FileError> {
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        selector.validate().map_err(|_| FileError::InvalidRequest)?;
        match selector {
            LocalFilePublishedEntrySelector::Root { root_id, security_generation } =>
                self.enter_root_generation_scoped(actor, root_id, Some(*security_generation), now, Some(&scope)),
            LocalFilePublishedEntrySelector::Directory { directory_anchor } =>
                self.enter_published_directory_scoped(actor, directory_anchor, now, Some(&scope)),
        }
    }
    pub fn list_in_browse_view(&self, actor: &TrustedFileActor, request: &LocalFileListRequest,
        lease: &LocalFileViewLease, now: u64) -> Result<LocalFileListPage, FileError> {
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        self.list_for_view(actor, request, now, read.as_ref(), Some(&scope))
    }
    pub fn read_preview_in_browse_view(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        entry_ref: &str, revision: &str, max_bytes: u32, now: u64) -> Result<Vec<u8>, FileError> {
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        self.resolve_browse_entry(actor, entry_ref, &scope, now)?;
        let bytes = self.read_preview(actor, entry_ref, revision, max_bytes, now)?;
        self.registry.lock().map_err(|_| FileError::Unavailable)?.check_browse_scope(&actor.binding(), &scope, now)?;
        Ok(bytes)
    }
    /// Refresh only the actual directory retained by this view. It cannot find
    /// a replacement by path, resurrect a stale root, or inherit stopped sharing.
    pub fn refresh_browse_directory(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<LocalFileViewDirectory, FileError> {
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        let (mut entry, name) = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), &scope, now)?;
            registry.browse_views.get(&scope.view_ref).and_then(|view| view.bookmark.clone()).ok_or(FileError::NotFound)?
        };
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        if actor.is_local_owner() {
            let (directory, actual) = self.owner_directory_for_browse(actor, &scope, &root, &entry, read.as_ref(), now)?;
            let (directory, refreshed) = directory.refreshed(&root, &entry, actual)?;
            return self.replace_directory_browse_page(actor, refreshed, name, &scope,
                Some(BrowseDirectoryReplacement { expected_bookmark: Some(entry), directory }), now);
        }
        self.check_directory_bindings(actor, &entry)?;
        let target = self.target(&root, &entry);
        let (refreshed, _) = qualify_known_file_action(self.authorization.as_ref(), actor, target,
            ServerFileAction::List, |_| {
                let native = self.open_directory_for_view(actor, &root, &entry, read.as_ref())?;
                let snapshot: StoredSnapshot = native.snapshot()?.into();
                if snapshot.identity != entry.snapshot.identity || snapshot.creation_time != entry.snapshot.creation_time {
                    return Err(FileError::StaleReference);
                }
                entry.snapshot = snapshot;
                self.check_directory_bindings(actor, &entry)?;
                let actual_target = self.target(&root, &entry);
                Ok((entry, actual_target))
            })?;
        self.replace_directory_browse_page(actor, refreshed, name, &scope, None, now)
    }
    pub(super) fn replace_directory_browse_page(&self, actor: &TrustedFileActor, entry: BoundEntry, name: String, scope: &BrowseScope,
        owner: Option<BrowseDirectoryReplacement>, now: u64)
        -> Result<LocalFileViewDirectory, FileError> {
        let root = self.root(&entry.root_id)?;
        let target = self.target(&root, &entry);
        let snapshot = self.authorization.action_snapshot(actor)?;
        let actions = self.allowed_actions(snapshot.as_deref(), actor, &target, None)?;
        if !actions.contains(&ServerFileAction::List) { return Err(FileError::Denied); }
        let action = ServerFileAction::List;
        let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, action)?;
        self.check_directory_bindings(actor, &entry)?;
        let id = token()?;
        let resolved_root = qualified_browse_root(actor, &root, &entry, &id)?;
        let mutation_actions = if self.root_is_quarantined(&root)? { vec![] }
            else { mutation_support::actions(actor, &root, &entry) };
        let read = self.browse_read_view();
        let mut attempt = BrowseReadAttempt(read.clone());
        let owner = owner.map(|owner| -> Result<_, FileError> {
            let directory = owner.directory.rebind(|cap| cap.with_read_view(read.as_ref()).map_err(Into::into))?;
            self.validate_owner_browse_lineage(actor, scope, owner.expected_bookmark.as_ref(), &entry,
                &directory, read.as_ref(), now)?;
            Ok(BrowseDirectoryReplacement { expected_bookmark: owner.expected_bookmark, directory })
        }).transpose()?;
        self.recheck_snapshot(snapshot.as_deref(), actor, &target, action, stamp)?;
        let actions = available_actions(root.network, &actions);
        let (mut result, old_read, old_directory) = self.registry.lock().map_err(|_| FileError::Unavailable)?
            .replace_directory(&actor.binding(), scope, id, entry, name, actions, read, owner, now)?;
        attempt.committed();
        if let Some(old) = old_read { old.close(); }
        drop(old_directory);
        result.resolved_root = Some(resolved_root);
        result.directory.mutation_actions = Some(mutation_actions);
        self.attach_display_directory(actor, &result.view, &mut result.directory, now)?;
        Ok(result)
    }
    /// Select a directory from this live page before replacing its generation.
    pub fn navigate_browse_directory(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        directory_ref: &str, now: u64) -> Result<LocalFileViewDirectory, FileError> {
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        let mut entry = self.resolve_browse_entry(actor, directory_ref, &scope, now)?;
        if !entry.snapshot.directory { return Err(FileError::Denied); }
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        if actor.is_local_owner() {
            let (current, _, _) = self.owner_browse_state(actor, &scope, now)?;
            let current = current.ok_or(FileError::NotFound)?;
            let (directory, parent_actual) = self.owner_directory_for_browse(actor, &scope, &root, &current, read.as_ref(), now)?;
            let component = directory.selected_component(&root, &current, &entry)?;
            let exclusions = self.private_exclusions()?;
            Self::assert_owner_browse_public_name(&exclusions, parent_actual, &component.name)?;
            if root.private_control.as_ref().is_some_and(|private|
                private.identity == component.identity || private.name_utf16 == component.name) {
                return Err(FileError::Denied);
            }
            let child = directory.current_cap()?.open_directory(&OsString::from_wide(&component.name))?;
            let actual = child.snapshot()?.into();
            Self::assert_public_entity(&exclusions, &actual)?;
            let (directory, entry) = directory.clicked_child(actor, &root, &current, &entry, child, actual)?;
            let name = display_name(&OsString::from_wide(&component.name));
            return self.replace_directory_browse_page(actor, entry, name, &scope,
                Some(BrowseDirectoryReplacement { expected_bookmark: Some(current), directory }), now);
        }
        let target = self.target(&root, &entry);
        let (entry, _) = qualify_known_file_action(self.authorization.as_ref(), actor, target,
            ServerFileAction::List, |_| {
                entry.snapshot = self.open_directory_for_view(actor, &root, &entry, read.as_ref())?.snapshot()?.into();
                self.check_directory_bindings(actor, &entry)?;
                let actual_target = self.target(&root, &entry);
                Ok((entry, actual_target))
            })?;
        let name = entry.path.last().map(|component| display_name(&OsString::from_wide(&component.name)))
            .unwrap_or(if actor.is_local_owner() { root.label.clone() } else { root.shared_name()? });
        self.replace_directory_browse_page(actor, entry, name, &scope, None, now)
    }
    /// The parent is taken from this view's strict component proof, not an old
    /// page ref or a UI path. Its own current permission is checked independently.
    pub fn parent_browse_directory(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<LocalFileViewDirectory, FileError> {
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        let entry = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_scope(&actor.binding(), &scope, now)?;
            registry.browse_views.get(&scope.view_ref).and_then(|view| view.bookmark.as_ref().map(|(entry, _)| entry.clone()))
                .ok_or(FileError::NotFound)?
        };
        if entry.path.is_empty() { return Err(FileError::NotFound); }
        let root = self.root(&entry.root_id)?;
        self.check_published(actor, &root)?;
        let target = self.target(&root, &entry);
        let action = ServerFileAction::List;
        if actor.is_local_owner() {
            let snapshot = self.authorization.action_snapshot(actor)?;
            let actions = self.allowed_actions(snapshot.as_deref(), actor, &target, None)?;
            if !actions.contains(&ServerFileAction::List) { return Err(FileError::Denied); }
            let stamp = self.authorize_in_snapshot(snapshot.as_deref(), actor, &target, action)?;
            let (directory, actual) = self.owner_directory_for_browse(actor, &scope, &root, &entry, read.as_ref(), now)?;
            let parent_actual = directory.parent_cap()?.snapshot()?.into();
            let (parent, parent_entry) = directory.parent(&root, &entry, actual, parent_actual)?;
            self.validate_owner_browse_lineage(actor, &scope, Some(&entry), &entry, &directory, read.as_ref(), now)?;
            self.recheck_snapshot(snapshot.as_deref(), actor, &target, action, stamp)?;
            let name = parent_entry.path.last().map(|component| display_name(&OsString::from_wide(&component.name)))
                .unwrap_or(root.label.clone());
            return self.replace_directory_browse_page(actor, parent_entry, name, &scope,
                Some(BrowseDirectoryReplacement { expected_bookmark: Some(entry), directory: parent }), now);
        }
        self.check_directory_bindings(actor, &entry)?;
        let parent_target = publications::parent_authorization_target(&root, &entry)?;
        let (parent_entry, _) = qualify_known_file_action(self.authorization.as_ref(), actor, parent_target,
            action, |qualified| {
                let stamp = self.authorize_in_snapshot(qualified.snapshot.as_deref(), actor, &target, action)?;
                if stamp != qualified.stamp { return Err(FileError::Conflict); }
                // The parent target is already authorized. Ancestors are
                // opened only to prove this child's held route and parent.
                let (_directory, parent) = self.open_directory_capturing_parent(actor, &root, &entry, read.as_ref(), true)?;
                let parent = parent.ok_or(FileError::StorageIntegrity)?;
                let actual: StoredSnapshot = parent.snapshot()?.into();
                Self::assert_public_entity(&self.private_exclusions()?, &actual)?;
                self.recheck_snapshot(qualified.snapshot.as_deref(), actor, &target, action, stamp)?;
                let mut parent_entry = entry;
                parent_entry.path.pop().ok_or(FileError::StorageIntegrity)?;
                parent_entry.snapshot = actual;
                if !actual.directory { return Err(FileError::StorageIntegrity); }
                parent_entry.root_publication = None;
                self.capture_directory_bindings(actor, &mut parent_entry)?;
                self.check_directory_bindings(actor, &parent_entry)?;
                let actual_target = self.target(&root, &parent_entry);
                Ok((parent_entry, actual_target))
            })?;
        let name = parent_entry.path.last().map(|component| display_name(&OsString::from_wide(&component.name)))
            .unwrap_or(if actor.is_local_owner() { root.label.clone() } else { root.shared_name()? });
        self.replace_directory_browse_page(actor, parent_entry, name, &scope, None, now)
    }
}
