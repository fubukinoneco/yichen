use super::*;

const OWNER_WINDOW_LIMIT: usize = 5;
const MEMBER_WINDOW_LIMIT: usize = 3;

/// A logical file window groups browse projections (including a cut fork).
/// It owns no module, transfer, filesystem handle or authorization grant.
pub(in crate::domain) struct FileWindow {
    owner: String,
    display: String,
    local: bool,
    anonymous: bool,
    last_display_at: u64,
    pub(super) active_view: Option<String>,
}
impl FileWindow {
    fn deadline(&self) -> u64 {
        if self.local { u64::MAX } else { self.last_display_at.saturating_add(VIEW_TTL_MS) }
    }
}

fn window_key(actor: &TrustedFileActor, key: &str) -> Result<String, FileError> {
    if key.is_empty() || key.len() > 192
        || !key.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c)) {
        return Err(FileError::InvalidRequest);
    }
    Ok(hex(&Sha256::digest(serde_json::json!([actor.display_binding(), key]).to_string().as_bytes())))
}

impl Registry {
    pub(super) fn remove_file_view(&mut self, id: &str) -> Option<BrowseState> {
        let removed = self.browse_views.remove(id)?;
        self.entries.retain(|_, row| row.scope.as_ref().is_none_or(|scope| scope.view_ref != id));
        self.cursors.retain(|_, row| row.scope.as_ref().is_none_or(|scope| scope.view_ref != id));
        self.root_choices.retain(|_, row| row.scope.as_ref().is_none_or(|scope| scope.view_ref != id));
        self.remove_display_view(id);
        if let Some(key) = &removed.window {
            let remaining = self.browse_views.iter().find(|(_, view)| view.window.as_ref() == Some(key))
                .map(|(id, _)| id.clone());
            if let Some(window) = self.file_windows.get_mut(key) {
                if window.active_view.as_deref() == Some(id) { window.active_view = remaining.clone(); }
                if window.anonymous && remaining.is_none() { self.file_windows.remove(key); }
            }
        }
        Some(removed)
    }
    fn remove_file_window(&mut self, key: &str) -> Vec<BrowseState> {
        self.file_windows.remove(key);
        let ids: Vec<_> = self.browse_views.iter().filter(|(_, view)| view.window.as_deref() == Some(key))
            .map(|(id, _)| id.clone()).collect();
        ids.into_iter().filter_map(|id| self.remove_file_view(&id)).collect()
    }
    pub(super) fn expire_file_windows(&mut self, now: u64) -> Vec<BrowseState> {
        let expired: Vec<_> = self.file_windows.iter().filter(|(_, window)| window.deadline() <= now)
            .map(|(key, _)| key.clone()).collect();
        let mut removed = Vec::new();
        for key in expired { removed.extend(self.remove_file_window(&key)); }
        let legacy: Vec<_> = self.browse_views.iter().filter(|(_, view)| view.window.is_none() && view.expires <= now)
            .map(|(id, _)| id.clone()).collect();
        removed.extend(legacy.into_iter().filter_map(|id| self.remove_file_view(&id)));
        removed
    }
    pub(super) fn observe_file_display(&mut self, actor: &TrustedFileActor, now: u64) {
        let display = actor.display_binding();
        for (key, window) in &mut self.file_windows {
            if window.display != display { continue; }
            window.last_display_at = window.last_display_at.max(now);
            let deadline = window.deadline();
            for view in self.browse_views.values_mut().filter(|view| view.window.as_ref() == Some(key)) {
                view.expires = deadline;
            }
        }
    }
    fn admit_file_window(&mut self, actor: &TrustedFileActor, key: String, anonymous: bool,
        id: String, read: Option<LocalFileReadView>, now: u64)
        -> Result<(LocalFileViewLease, Vec<BrowseState>), FileError> {
        let owner = actor.navigation_owner();
        let display = actor.display_binding();
        let active = self.file_windows.get(&key).and_then(|window| window.active_view.as_ref())
            .and_then(|id| self.browse_views.get(id).map(|state| (id.clone(), state)));
        if let Some((id, state)) = &active
            && state.actor == actor.binding() && state.read.as_ref().is_none_or(|read| !read.is_closed()) {
            return Ok((LocalFileViewLease { view_ref: id.clone(), page_generation: state.generation }, Vec::new()));
        }
        let is_new = !self.file_windows.contains_key(&key);
        let limit = if actor.is_local_owner() { OWNER_WINDOW_LIMIT } else { MEMBER_WINDOW_LIMIT };
        if is_new && self.file_windows.values().filter(|window| window.owner == owner).count() >= limit {
            return Err(FileError::LimitExceeded);
        }
        let own_views = self.browse_views.values().filter(|view| view.window.as_ref() == Some(&key)).count();
        if self.browse_views.len().saturating_sub(own_views) >= VIEW_LIMIT { return Err(FileError::LimitExceeded); }
        if self.browse_views.contains_key(&id) { return Err(FileError::Conflict); }
        let bookmark = active.and_then(|(_, state)| state.bookmark.clone());
        let previous = self.file_windows.remove(&key);
        let last_display_at = previous.as_ref().map_or(now, |window| window.last_display_at.max(now));
        let removed = self.remove_file_window(&key);
        let window = FileWindow { owner, display, local: actor.is_local_owner(), anonymous,
            last_display_at, active_view: Some(id.clone()) };
        let expires = window.deadline();
        self.file_windows.insert(key.clone(), window);
        self.browse_views.insert(id.clone(), BrowseState { actor: actor.binding(), generation: 1, expires,
            read, bookmark, owner_directory: None, window: Some(key) });
        // Re-authentication preserves only location evidence, not old-session
        // refs, capabilities, cursors or directory handles.
        Ok((LocalFileViewLease { view_ref: id, page_generation: 1 }, removed))
    }
}

fn release_views(views: Vec<BrowseState>) {
    for view in views { if let Some(read) = view.read { read.close(); } }
}

impl LocalFileManager {
    pub fn open_file_window(&self, actor: &TrustedFileActor, key: Option<&str>, now: u64)
        -> Result<LocalFileViewLease, FileError> {
        self.check_actor(actor)?;
        let anonymous = key.is_none();
        let generated = if anonymous { Some(token()?) } else { None };
        let key = window_key(actor, key.or(generated.as_deref()).ok_or(FileError::InvalidRequest)?)?;
        let id = token()?;
        let read = self.browse_read_view();
        let mut attempt = BrowseReadAttempt(read.clone());
        let mut removed = Vec::new();
        let result = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            removed.extend(registry.expire_file_windows(now));
            registry.observe_file_display(actor, now);
            registry.admit_file_window(actor, key, anonymous, id.clone(), read, now)
        };
        let result = result.map(|(lease, old)| {
            removed.extend(old);
            if lease.view_ref == id { attempt.committed(); }
            lease
        });
        release_views(removed);
        result
    }
    /// Called only from authenticated native activity. No filesystem probing or
    /// enumeration is performed, and another device cannot keep this one alive.
    pub fn observe_file_display(&self, actor: &TrustedFileActor, now: u64) -> Result<(), FileError> {
        let (removed, present) = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            let removed = registry.expire_file_windows(now);
            let present = registry.file_windows.values().any(|window| window.display == actor.display_binding());
            (removed, present)
        };
        release_views(removed);
        if !present { return Ok(()); }
        self.check_actor(actor)?;
        self.registry.lock().map_err(|_| FileError::Unavailable)?.observe_file_display(actor, now);
        Ok(())
    }
    pub fn expire_file_windows(&self, now: u64) -> Result<usize, FileError> {
        let removed = self.registry.lock().map_err(|_| FileError::Unavailable)?.expire_file_windows(now);
        let count = removed.len();
        release_views(removed);
        Ok(count)
    }
    /// Native identity-scope teardown affects display only, not the retained
    /// module or accepted work that still holds this manager.
    pub fn release_owner_file_windows(&self) -> Result<(), FileError> {
        let removed = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            let keys: Vec<_> = registry.file_windows.iter().filter(|(_, window)| window.local)
                .map(|(key, _)| key.clone()).collect();
            let mut removed = Vec::new();
            for key in keys { removed.extend(registry.remove_file_window(&key)); }
            removed
        };
        release_views(removed);
        Ok(())
    }
    pub fn close_file_window(&self, actor: &TrustedFileActor, key: &str, now: u64) -> Result<(), FileError> {
        self.check_actor(actor)?;
        let key = window_key(actor, key)?;
        let removed = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            let mut removed = registry.expire_file_windows(now);
            removed.extend(registry.remove_file_window(&key));
            removed
        };
        // Accepted effects and transfer preparations have their own authority
        // and native work; closing browse resources never cancels that work.
        release_views(removed);
        Ok(())
    }
    /// Home can supersede an in-flight page. An opaque ref plus the current
    /// authenticated device proves its family; a future generation is invalid.
    pub fn home_file_window(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<LocalFileViewLease, FileError> {
        self.check_actor(actor)?;
        lease.validate().map_err(|_| FileError::InvalidRequest)?;
        self.observe_file_display(actor, now)?;
        let read = self.browse_read_view();
        let mut attempt = BrowseReadAttempt(read.clone());
        let (next, old_read, old_directory) = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            let state = registry.browse_views.get(&lease.view_ref).ok_or(FileError::StaleReference)?;
            let key = state.window.as_ref().ok_or(FileError::Denied)?;
            let window = registry.file_windows.get(key).ok_or(FileError::StaleReference)?;
            if window.display != actor.display_binding() || window.owner != actor.navigation_owner() {
                return Err(FileError::Denied);
            }
            if lease.page_generation > state.generation { return Err(FileError::StaleReference); }
            let next = state.generation.checked_add(1).ok_or(FileError::LimitExceeded)?;
            let scope = BrowseScope { view_ref: lease.view_ref.clone(), page_generation: state.generation };
            registry.release_browse_scope(&scope);
            let state = registry.browse_views.get_mut(&lease.view_ref).ok_or(FileError::StaleReference)?;
            state.actor = actor.binding();
            state.generation = next;
            state.bookmark = None;
            (next, std::mem::replace(&mut state.read, read), state.owner_directory.take())
        };
        attempt.committed();
        if let Some(read) = old_read { read.close(); }
        drop(old_directory);
        Ok(LocalFileViewLease { view_ref: lease.view_ref.clone(), page_generation: next })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn owner() -> TrustedFileActor { TrustedFileActor::LocalOwner { owner_id: "owner".into(),
        personal_workspace_id: "personal".into(), device_id: "local".into() } }
    fn member(device: &str, session: &str) -> TrustedFileActor { TrustedFileActor::ServerMember {
        workspace_id: "server".into(), session_id: session.into(), member_id: "member".into(),
        device_id: device.into(), connection_epoch: 1 } }
    fn open(registry: &mut Registry, actor: &TrustedFileActor, key: &str, id: char, now: u64) -> Result<LocalFileViewLease, FileError> {
        let expired = registry.expire_file_windows(now);
        assert!(expired.iter().all(|view| view.read.is_none()));
        registry.observe_file_display(actor, now);
        registry.admit_file_window(actor, window_key(actor, key)?, false, id.to_string().repeat(64), None, now).map(|(view, _)| view)
    }
    #[test]
    fn file_windows_owner_five_no_idle_expiry_and_member_three_across_devices() {
        let mut registry = Registry::default();
        for (index, id) in ['a', 'b', 'c', 'd', 'e'].into_iter().enumerate() {
            open(&mut registry, &owner(), &format!("window-{index}"), id, 1).unwrap();
        }
        assert_eq!(open(&mut registry, &owner(), "sixth", 'f', 1), Err(FileError::LimitExceeded));
        assert!(registry.expire_file_windows(VIEW_TTL_MS * 100).is_empty());
        let a = member("a", "short-1"); let b = member("b", "short-2");
        open(&mut registry, &a, "one", 'g', VIEW_TTL_MS * 100).unwrap();
        open(&mut registry, &a, "two", 'h', VIEW_TTL_MS * 100).unwrap();
        open(&mut registry, &b, "three", 'i', VIEW_TTL_MS * 100).unwrap();
        assert_eq!(open(&mut registry, &b, "four", 'j', VIEW_TTL_MS * 100), Err(FileError::LimitExceeded));
        assert_eq!(registry.file_windows.len(), 8);
    }
    #[test]
    fn file_windows_authenticated_device_activity_not_session_or_other_device_keeps_alive() {
        let mut registry = Registry::default();
        let a = member("a", "short-1"); let b = member("b", "short-2");
        let old = open(&mut registry, &a, "one", 'a', 10).unwrap();
        let second = open(&mut registry, &b, "two", 'b', 10).unwrap();
        registry.observe_file_display(&b, VIEW_TTL_MS);
        assert_eq!(registry.expire_file_windows(10 + VIEW_TTL_MS).len(), 1);
        assert!(!registry.browse_views.contains_key(&old.view_ref));
        assert!(registry.browse_views.contains_key(&second.view_ref));
        let old_b = member("b", "refreshed-session");
        let rebound = open(&mut registry, &old_b, "two", 'c', 11 + VIEW_TTL_MS).unwrap();
        assert_eq!(registry.file_windows.len(), 1);
        assert_ne!(second.view_ref, rebound.view_ref);
        assert_eq!(registry.check_browse_scope(&b.binding(), &BrowseScope::from_lease(&second).unwrap(), 11 + VIEW_TTL_MS), Err(FileError::StaleReference));
        registry.observe_file_display(&old_b, VIEW_TTL_MS * 2);
        assert!(registry.expire_file_windows(VIEW_TTL_MS * 2 + 1).is_empty());
    }
    #[test]
    fn file_window_close_releases_forks_and_refs_without_charging_another_window() {
        let mut registry = Registry::default();
        let actor = owner();
        let view = open(&mut registry, &actor, "one", 'a', 1).unwrap();
        let key = window_key(&actor, "one").unwrap();
        let fork_id = "b".repeat(64);
        registry.browse_views.insert(fork_id.clone(), BrowseState {
            actor: actor.binding(), generation: 1, expires: u64::MAX, read: None,
            bookmark: None, owner_directory: None, window: Some(key.clone()),
        });
        registry.cursors.insert("c".repeat(64), Cursor { actor: actor.binding(),
            directory_ref: "d".repeat(64), revision: "e".repeat(64),
            stamp: FileAuthorizationStamp { member_revision: 0 }, offset: 1,
            expires: u64::MAX, scope: Some(BrowseScope::from_lease(&view).unwrap()), member_names: None });
        registry.cursors.insert("f".repeat(64), Cursor { actor: actor.binding(),
            directory_ref: "d".repeat(64), revision: "e".repeat(64),
            stamp: FileAuthorizationStamp { member_revision: 0 }, offset: 1,
            expires: u64::MAX, scope: Some(BrowseScope { view_ref: fork_id, page_generation: 1 }), member_names: None });
        assert_eq!(registry.file_windows.len(), 1);
        assert!(registry.remove_file_window(&window_key(&member("other-device", "session"), "one").unwrap()).is_empty());
        assert_eq!(registry.browse_views.len(), 2, "window keys alone do not confer another actor's authority");
        assert_eq!(registry.remove_file_window(&key).len(), 2);
        assert!(registry.file_windows.is_empty());
        assert!(registry.browse_views.is_empty());
        assert!(registry.cursors.is_empty());
        assert!(registry.remove_file_window(&key).is_empty(), "close is idempotent");
        open(&mut registry, &actor, "one", 'g', 2).unwrap();
        assert_eq!(registry.file_windows.len(), 1, "a closed key can start a fresh family immediately");
    }
}
