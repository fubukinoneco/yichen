use super::*;
use hmac::{Hmac, Mac};

mod navigation;

const DISPLAY_QUALIFIED_LIMIT: usize = 256;
const DISPLAY_CURSOR_IDLE_MS: u64 = 300_000;

pub(super) struct DisplayDirectory { scope: BrowseScope, directory_ref: String }
pub(super) struct DisplayScan {
    actor: String,
    scope: BrowseScope,
    directory_ref: String,
    revision: String,
    stamp: FileAuthorizationStamp,
    expires: u64,
    native: crate::native_backend::DisplayCursor,
}
pub(super) struct DisplayQualified { scope: BrowseScope, key: String, order: u64 }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplaySelector {
    view_ref: String,
    page_generation: u64,
    directory_ref: String,
    parent: StoredSnapshot,
    name: Option<Vec<u16>>,
    observed: StoredSnapshot,
}

fn display_key(selector: &str) -> String { hex(&Sha256::digest(selector.as_bytes())) }

fn decode_hex(value: &str) -> Result<Vec<u8>, FileError> {
    if value.len() % 2 != 0 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(FileError::InvalidRequest);
    }
    value.as_bytes().chunks_exact(2).map(|pair| {
        let digit = |byte: u8| (byte as char).to_digit(16).ok_or(FileError::InvalidRequest);
        Ok(((digit(pair[0])? << 4) | digit(pair[1])?) as u8)
    }).collect()
}

fn sign_selector(key: &[u8; 32], actor: &str, selector: &DisplaySelector) -> Result<String, FileError> {
    let body = serde_json::to_vec(selector).map_err(|_| FileError::Unavailable)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| FileError::Unavailable)?;
    mac.update(b"yichen.local-files.display.v1\0");
    mac.update(&(actor.len() as u64).to_le_bytes());
    mac.update(actor.as_bytes());
    mac.update(&body);
    let value = format!("{}.{}", hex(&body), hex(&mac.finalize().into_bytes()));
    if value.len() > 8192 { return Err(FileError::LimitExceeded); }
    Ok(value)
}

fn verify_selector(key: &[u8; 32], actor: &str, value: &str) -> Result<DisplaySelector, FileError> {
    if value.len() > 8192 { return Err(FileError::InvalidRequest); }
    let (body, signature) = value.split_once('.').ok_or(FileError::InvalidRequest)?;
    let body = decode_hex(body)?;
    let signature = decode_hex(signature)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| FileError::Unavailable)?;
    mac.update(b"yichen.local-files.display.v1\0");
    mac.update(&(actor.len() as u64).to_le_bytes());
    mac.update(actor.as_bytes());
    mac.update(&body);
    mac.verify_slice(&signature).map_err(|_| FileError::Denied)?;
    serde_json::from_slice(&body).map_err(|_| FileError::InvalidRequest)
}

fn same_entity(expected: StoredSnapshot, actual: StoredSnapshot) -> bool {
    expected.identity == actual.identity && expected.directory == actual.directory
        && expected.creation_time > 0 && expected.creation_time == actual.creation_time
}

fn matches_display_qualification(observed: StoredSnapshot, mut actual: StoredSnapshot) -> bool {
    // Windows enumeration and handle metadata can report different directory
    // EOF values. Keep every real version field, and install the actual snapshot.
    if observed.directory && actual.directory { actual.length = observed.length; }
    observed == actual
}

fn version_mismatch_checkpoint(observed: StoredSnapshot, actual: StoredSnapshot) -> &'static str {
    if observed.identity != actual.identity { "version_identity" }
    else if observed.creation_time != actual.creation_time { "version_birth" }
    else if observed.directory != actual.directory { "version_type" }
    else if !observed.directory && observed.length != actual.length { "version_length" }
    else if observed.last_write_time != actual.last_write_time { "version_last_write" }
    else if observed.change_time != actual.change_time { "version_change" }
    else if observed.attributes != actual.attributes { "version_attributes" }
    else { "observed_version" }
}

#[derive(Debug, PartialEq)]
enum ChildMetadataOutcome { Current(StoredSnapshot), Denied, Changed }

fn child_metadata_outcome(value: Result<yichen_file_native::ObjectSnapshot, yichen_file_native::NativeError>)
    -> Result<ChildMetadataOutcome, FileError> {
    match value {
        Ok(actual) => Ok(ChildMetadataOutcome::Current(actual.into())),
        Err(yichen_file_native::NativeError::AccessDenied) => Ok(ChildMetadataOutcome::Denied),
        // A vanished or busy child has no current operational authority. Keep
        // this classification inside the child result, never the parent batch.
        Err(yichen_file_native::NativeError::NotFound | yichen_file_native::NativeError::Conflict) =>
            Ok(ChildMetadataOutcome::Changed),
        Err(error) => Err(error.into()),
    }
}

fn check_selector_context(selector: &DisplaySelector, scope: &BrowseScope, directory_ref: &str,
    parent: StoredSnapshot) -> Result<(), FileError> {
    if selector.view_ref != scope.view_ref || selector.page_generation != scope.page_generation
        || selector.directory_ref != directory_ref || !same_entity(selector.parent, parent) {
        return Err(FileError::StaleReference);
    }
    Ok(())
}

impl Registry {
    fn issue_display_results(&mut self, actor: &str, scope: &BrowseScope,
        entries: Vec<(String, EntryLease, String)>, denied_keys: &BTreeSet<String>, now: u64) -> Result<(), FileError> {
        self.check_browse_scope(actor, scope, now)?;
        if !entries.is_empty() { self.issue_display_batch(entries, scope, now)?; }
        // Retirement cannot fail after the healthy batch has been committed.
        let retire: BTreeSet<_> = self.display_qualified.iter().filter(|(_, row)|
            &row.scope == scope && denied_keys.contains(&row.key)).map(|(id, _)| id.clone()).collect();
        self.entries.retain(|id, _| !retire.contains(id));
        self.display_qualified.retain(|id, _| !retire.contains(id));
        Ok(())
    }

    pub(super) fn release_display_scope(&mut self, scope: &BrowseScope) {
        self.display_directories.retain(|_, row| &row.scope != scope);
        self.display_cursors.retain(|_, row| &row.scope != scope);
        self.display_qualified.retain(|_, row| &row.scope != scope);
    }
    pub(super) fn remove_display_view(&mut self, id: &str) {
        self.display_directories.remove(id);
        self.display_cursors.retain(|_, row| row.scope.view_ref != id);
        self.display_qualified.retain(|_, row| row.scope.view_ref != id);
    }

    fn issue_display_batch(&mut self, entries: Vec<(String, EntryLease, String)>,
        scope: &BrowseScope, now: u64) -> Result<(), FileError> {
        if entries.is_empty() || entries.len() > 64 { return Err(FileError::LimitExceeded); }
        let actor = &entries[0].1.actor;
        self.check_browse_scope(actor, scope, now)?;
        if entries.iter().any(|(_, row, _)| row.actor != *actor || row.scope.as_ref() != Some(scope)) {
            return Err(FileError::Denied);
        }
        let keys: BTreeSet<_> = entries.iter().map(|(_, _, key)| key).collect();
        let ids: BTreeSet<_> = entries.iter().map(|(id, _, _)| id).collect();
        if keys.len() != entries.len() || ids.len() != entries.len()
            || ids.iter().any(|id| self.entries.contains_key(*id)) { return Err(FileError::InvalidRequest); }
        let mut remove: BTreeSet<String> = self.display_qualified.iter()
            .filter(|(_, row)| &row.scope == scope && keys.contains(&row.key))
            .map(|(id, _)| id.clone()).collect();
        let mut existing: Vec<_> = self.display_qualified.iter()
            .filter(|(id, row)| &row.scope == scope && !remove.contains(*id)
                && self.entries.get(*id).is_some_and(|lease| lease.expires > now))
            .map(|(id, row)| (row.order, id.clone())).collect();
        existing.sort_unstable();
        let excess = existing.len().saturating_add(entries.len()).saturating_sub(DISPLAY_QUALIFIED_LIMIT);
        remove.extend(existing.into_iter().take(excess).map(|(_, id)| id));
        let remaining = self.entries.iter().filter(|(id, row)| row.expires > now && !remove.contains(*id)).count();
        let order = self.display_issue_order.checked_add(1).ok_or(FileError::LimitExceeded)?;
        if entries.len() > REF_LIMIT.saturating_sub(remaining) { return Err(FileError::LimitExceeded); }
        // Only display-issued rows in this exact view may be retired. Accepted
        // intents, held transfers, ordinary refs and other views are untouched.
        self.entries.retain(|id, row| row.expires > now && !remove.contains(id));
        self.display_qualified.retain(|id, _| self.entries.contains_key(id));
        let leases: Vec<_> = entries.iter().map(|(id, row, _)| (id.clone(), row.clone())).collect();
        self.issue_batch(leases, None, now)?;
        self.display_issue_order = order;
        for (id, _, key) in entries {
            self.display_qualified.insert(id, DisplayQualified { scope: scope.clone(), key, order });
        }
        Ok(())
    }
}

impl LocalFileManager {
    #[cfg(feature = "read-diagnostics")]
    pub fn display_reference_counts(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease, now: u64)
        -> Result<(usize, usize, usize), FileError> {
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let (scope, _) = self.browse_scope(actor, lease, now)?;
        let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        Ok((registry.entries.len(), registry.display_qualified.values().filter(|row| row.scope == scope).count(),
            registry.display_cursors.values().filter(|row| row.scope == scope).count()))
    }
    pub(super) fn attach_display_directory(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        response: &mut LocalFileEntryView, now: u64) -> Result<(), FileError> {
        if !actor.is_local_owner() { return Ok(()); }
        let scope = BrowseScope::from_lease(lease)?;
        let (entry, lineage, _) = self.owner_browse_state(actor, &scope, now)?;
        let Some(entry) = entry else { return Ok(()); };
        let root = self.root(&entry.root_id)?;
        if root.network || entry.snapshot.creation_time <= 0 || lineage.as_ref().is_none_or(|lineage|
            lineage.current_cap().map_or(true, |cap| !cap.is_browse_read_only())) { return Ok(()); }
        let selector = sign_selector(&self.display_signing_key, &actor.binding(), &DisplaySelector {
            view_ref: scope.view_ref.clone(), page_generation: scope.page_generation,
            directory_ref: response.entry_ref.clone(), parent: entry.snapshot,
            name: None, observed: entry.snapshot,
        })?;
        let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        registry.check_browse_bookmark(&actor.binding(), &scope, Some(&entry), now)?;
        registry.display_directories.insert(scope.view_ref.clone(), DisplayDirectory {
            scope, directory_ref: response.entry_ref.clone() });
        response.display_selector = Some(selector);
        Ok(())
    }

    pub(super) fn has_display_directory(&self, actor: &TrustedFileActor, scope: &BrowseScope,
        directory_ref: &str, now: u64) -> Result<bool, FileError> {
        if !actor.is_local_owner() { return Ok(false); }
        let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        registry.check_browse_scope(&actor.binding(), scope, now)?;
        let Some(current) = registry.display_directories.get(&scope.view_ref) else { return Ok(false); };
        if current.scope != *scope || current.directory_ref != directory_ref { return Err(FileError::StaleReference); }
        Ok(true)
    }

    pub(super) fn list_display_directory(&self, actor: &TrustedFileActor, request: &LocalFileListRequest,
        scope: &BrowseScope, read: Option<&LocalFileReadView>, now: u64) -> Result<LocalFileListPage, FileError> {
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let (bookmark, _, _) = self.owner_browse_state(actor, scope, now)?;
        let mut parent = bookmark.ok_or(FileError::StaleReference)?;
        let root = self.root(&parent.root_id)?;
        if root.network { return Err(FileError::Denied); }
        self.check_published(actor, &root)?;
        let (lineage, current) = self.owner_directory_for_browse(actor, scope, &root, &parent, read, now)?;
        parent.snapshot = current;
        let target = self.target(&root, &parent);
        let policy = self.authorization.action_snapshot(actor)?;
        let stamp = self.authorize_in_snapshot(policy.as_deref(), actor, &target, ServerFileAction::List)?;
        let revision = object_revision(current);
        let mut scan = {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_bookmark(&actor.binding(), scope, Some(&parent), now)?;
            registry.display_cursors.retain(|_, row| row.expires > now);
            if let Some(id) = &request.cursor {
                let scan = registry.display_cursors.remove(id).ok_or(FileError::StaleReference)?;
                if scan.actor != actor.binding() || scan.scope != *scope || scan.directory_ref != request.directory_ref
                    || scan.revision != revision || scan.stamp != stamp { return Err(FileError::Conflict); }
                Some(scan)
            } else {
                registry.display_cursors.retain(|_, row| &row.scope != scope);
                if registry.display_cursors.len() >= CURSOR_LIMIT { return Err(FileError::LimitExceeded); }
                None
            }
        };
        if scan.is_none() {
            scan = Some(DisplayScan { actor: actor.binding(), scope: scope.clone(),
                directory_ref: request.directory_ref.clone(), revision: revision.clone(), stamp,
                expires: now.saturating_add(DISPLAY_CURSOR_IDLE_MS), native: lineage.current_cap()?.open_display_cursor()? });
        }
        let mut scan = scan.ok_or(FileError::Unavailable)?;
        let exclusions = self.private_exclusions()?;
        let mut entries = Vec::with_capacity(request.page_size as usize);
        let mut more = true;
        let mut scanned = 0;
        while entries.len() < request.page_size as usize && more && scanned < SCAN_LIMIT {
            let take = (request.page_size as usize - entries.len()).min(64);
            let (observations, has_more) = scan.native.next_page(take)?;
            scanned += observations.len();
            more = has_more;
            for observed in observations {
                let name: Vec<_> = observed.name.encode_wide().collect();
                let snapshot: StoredSnapshot = observed.snapshot.into();
                match Self::assert_owner_browse_public_name(&exclusions, current, &name) {
                    Ok(()) => {}, Err(FileError::Denied) => continue, Err(error) => return Err(error),
                }
                if Self::assert_public_entity(&exclusions, &snapshot).is_err()
                    || snapshot.attributes & 0x400 != 0
                    || root.private_control.as_ref().is_some_and(|private|
                        private.name_utf16 == name || private.identity == snapshot.identity) { continue; }
                let selector = sign_selector(&self.display_signing_key, &actor.binding(), &DisplaySelector {
                    view_ref: scope.view_ref.clone(), page_generation: scope.page_generation,
                    directory_ref: request.directory_ref.clone(), parent: current, name: Some(name), observed: snapshot,
                })?;
                entries.push(LocalFileEntryView { entry_ref: display_key(&selector), display_name: display_name(&observed.name),
                    kind: if snapshot.directory { LocalFileEntryKind::Directory } else { LocalFileEntryKind::File },
                    revision: object_revision(snapshot), byte_length: (!snapshot.directory).then_some(snapshot.length),
                    allowed_actions: vec![ServerFileAction::List], mutation_actions: None, display_selector: Some(selector) });
            }
        }
        if current != lineage.current_cap()?.snapshot()?.into() { return Err(FileError::Conflict); }
        self.validate_owner_browse_lineage(actor, scope, Some(&parent), &parent, &lineage, read, now)?;
        self.recheck_snapshot(policy.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
        let next_cursor = if more { Some(token()?) } else { None };
        scan.expires = now.saturating_add(DISPLAY_CURSOR_IDLE_MS);
        let resolved_root = self.resolved_list_browse_root(actor, &root, &parent, &request.directory_ref, Some(scope), now)?;
        {
            let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_bookmark(&actor.binding(), scope, Some(&parent), now)?;
            if let Some(id) = &next_cursor {
                if registry.display_cursors.contains_key(id) || registry.display_cursors.len() >= CURSOR_LIMIT {
                    return Err(FileError::LimitExceeded);
                }
                registry.display_cursors.insert(id.clone(), scan);
            }
        }
        Ok(LocalFileListPage { directory_ref: request.directory_ref.clone(), revision, entries, next_cursor, resolved_root })
    }

    /// Reopens only the requested aliases under the exact live owner bookmark.
    /// Display observations never enter an effect, preview or transfer directly.
    pub fn qualify_display_entries(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        request: &LocalFileQualificationRequest, now: u64) -> Result<Vec<LocalFileQualificationOutcome>, FileError> {
        self.qualify_display_entries_observed(actor, lease, request, now, |_, _| {})
    }

    /// Host-only observation of the original per-child native metadata result.
    /// No selector, name, path, or capability is passed to the observer.
    pub fn qualify_display_entries_observed(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        request: &LocalFileQualificationRequest, now: u64,
        observe: impl FnMut(usize, Option<yichen_file_native::NativeError>))
        -> Result<Vec<LocalFileQualificationOutcome>, FileError> {
        self.qualify_display_entries_traced(actor, lease, request, now, observe, |_| {})
    }

    /// Fixed checkpoints contain categories only, never observed private values.
    pub fn qualify_display_entries_traced(&self, actor: &TrustedFileActor, lease: &LocalFileViewLease,
        request: &LocalFileQualificationRequest, now: u64,
        mut observe: impl FnMut(usize, Option<yichen_file_native::NativeError>),
        mut checkpoint: impl FnMut(&'static str))
        -> Result<Vec<LocalFileQualificationOutcome>, FileError> {
        checkpoint("request");
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        if request.selectors.iter().collect::<BTreeSet<_>>().len() != request.selectors.len() {
            return Err(FileError::InvalidRequest);
        }
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        checkpoint("view");
        let (scope, read) = self.browse_scope(actor, lease, now)?;
        checkpoint("selector_signature");
        let descriptors: Vec<_> = request.selectors.iter().map(|value|
            verify_selector(&self.display_signing_key, &actor.binding(), value)).collect::<Result<_, _>>()?;
        checkpoint("parent_binding");
        let (bookmark, _, _) = self.owner_browse_state(actor, &scope, now)?;
        let mut parent = bookmark.ok_or(FileError::StaleReference)?;
        let root = self.root(&parent.root_id)?;
        if root.network { return Err(FileError::Denied); }
        self.check_published(actor, &root)?;
        checkpoint("parent_lineage");
        let (lineage, current) = self.owner_directory_for_browse(actor, &scope, &root, &parent, read.as_ref(), now)?;
        parent.snapshot = current;
        let exclusions = self.private_exclusions()?;
        checkpoint("preauth");
        let policy = self.authorization.action_snapshot(actor)?;
        let parent_target = self.target(&root, &parent);
        let stamp = self.authorize_in_snapshot(policy.as_deref(), actor, &parent_target, ServerFileAction::List)?;
        let directory_ref = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_bookmark(&actor.binding(), &scope, Some(&parent), now)?;
            registry.display_directories.get(&scope.view_ref).filter(|row| row.scope == scope)
                .map(|row| row.directory_ref.clone()).ok_or(FileError::StaleReference)?
        };
        let mut names = Vec::new();
        checkpoint("selector_context");
        for descriptor in &descriptors {
            check_selector_context(descriptor, &scope, &directory_ref, current)?;
            if let Some(name) = &descriptor.name {
                Self::assert_owner_browse_public_name(&exclusions, current, name)?;
                names.push(OsString::from_wide(name));
            }
        }
        checkpoint("child_metadata");
        let metadata = lineage.current_cap()?.metadata_batch(&names)?;
        if metadata.len() != names.len() { return Err(FileError::Unavailable); }
        for (slot, result) in descriptors.iter().enumerate().filter(|(_, row)| row.name.is_some()).map(|(slot, _)| slot).zip(&metadata) {
            observe(slot, result.as_ref().err().copied());
        }
        let mut metadata = metadata.into_iter();
        let mut children = Vec::with_capacity(descriptors.len());
        let mut child_slots = Vec::with_capacity(descriptors.len());
        let mut denied_keys = BTreeSet::new();
        let mut response: Vec<_> = request.selectors.iter().map(|selector|
            LocalFileQualificationOutcome::Denied { display_selector: selector.clone() }).collect();
        for (slot, descriptor) in descriptors.iter().enumerate() {
            checkpoint("observed_version");
            let mut child = parent.clone();
            let name = if let Some(name) = &descriptor.name {
                let result = metadata.next().ok_or(FileError::Unavailable)?;
                let actual = match child_metadata_outcome(result)? {
                    ChildMetadataOutcome::Current(actual) => actual,
                    ChildMetadataOutcome::Denied => {
                        denied_keys.insert(display_key(&request.selectors[slot]));
                        continue;
                    }
                    ChildMetadataOutcome::Changed => {
                        response[slot] = LocalFileQualificationOutcome::Changed {
                            display_selector: request.selectors[slot].clone(),
                        };
                        denied_keys.insert(display_key(&request.selectors[slot]));
                        continue;
                    }
                };
                if !matches_display_qualification(descriptor.observed, actual) {
                    checkpoint(version_mismatch_checkpoint(descriptor.observed, actual));
                    // One volatile child must not revoke healthy siblings. This
                    // selector receives no authority and its old lease retires
                    // only after the shared parent/view/postauth CAS succeeds.
                    response[slot] = LocalFileQualificationOutcome::Changed {
                        display_selector: request.selectors[slot].clone(),
                    };
                    denied_keys.insert(display_key(&request.selectors[slot]));
                    continue;
                }
                Self::assert_public_entity(&exclusions, &actual)?;
                if actual.attributes & 0x400 != 0 || root.private_control.as_ref().is_some_and(|private|
                    private.name_utf16 == *name || private.identity == actual.identity) { return Err(FileError::Denied); }
                child.path.push(BoundComponent { name: name.clone(), identity: actual.identity,
                    creation_time: Some(actual.creation_time) });
                child.snapshot = actual;
                display_name(&OsString::from_wide(name))
            } else {
                if !same_entity(descriptor.observed, current) { return Err(FileError::StaleReference); }
                self.registry.lock().map_err(|_| FileError::Unavailable)?
                    .display_bookmark_name(&actor.binding(), &scope, now)?
            };
            children.push((child, name));
            child_slots.push(slot);
        }
        checkpoint("child_bindings");
        let observation = self.start_directory_permission_observation(&root)?;
        if self.bind_child_batch(actor, &mut children, observation)?.iter().any(|valid| !valid) { return Err(FileError::Conflict); }
        let mut leases = Vec::with_capacity(children.len());
        for ((child, name), slot) in children.iter().zip(child_slots) {
            let selector = &request.selectors[slot];
            let target = self.target(&root, child);
            let actions = self.allowed_actions(policy.as_deref(), actor, &target, Some(stamp))?;
            if !actions.contains(&ServerFileAction::List) { return Err(FileError::Denied); }
            let id = token()?;
            response[slot] = LocalFileQualificationOutcome::Qualified {
                observed_revision: object_revision(descriptors[slot].observed),
                entry: LocalFileEntryView { entry_ref: id.clone(), display_name: name.clone(),
                kind: if child.snapshot.directory { LocalFileEntryKind::Directory } else { LocalFileEntryKind::File },
                revision: object_revision(child.snapshot), byte_length: (!child.snapshot.directory).then_some(child.snapshot.length),
                allowed_actions: actions, mutation_actions: Some(if self.root_is_quarantined(&root)? { vec![] }
                    else { mutation_support::actions(actor, &root, child) }), display_selector: Some(selector.clone()) } };
            leases.push((id, EntryLease { actor: actor.binding(), expires: now.saturating_add(REF_TTL_MS),
                entry: child.clone(), scope: Some(scope.clone()) }, display_key(selector)));
        }
        checkpoint("postauth");
        self.recheck_snapshot(policy.as_deref(), actor, &parent_target, ServerFileAction::List, stamp)?;
        let checked: Vec<_> = children.iter().map(|(entry, _)| entry).collect();
        self.recheck_entry_batch(actor, &checked)?;
        checkpoint("parent_lineage_after");
        self.validate_owner_browse_lineage(actor, &scope, Some(&parent), &parent, &lineage, read.as_ref(), now)?;
        checkpoint("page_cas");
        let mut registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
        registry.check_browse_bookmark(&actor.binding(), &scope, Some(&parent), now)?;
        // Retire an earlier qualification of a denied/changed selector only after
        // every parent, lineage, authorization and healthy-child check succeeds.
        registry.issue_display_results(&actor.binding(), &scope, leases, &denied_keys, now)?;
        drop(registry);
        checkpoint("qualified");
        Ok(response)
    }
}

#[cfg(test)]
mod tests;
