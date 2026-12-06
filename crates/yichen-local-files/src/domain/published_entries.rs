use super::*;
use crate::directory_publication::DirectoryPublication;
use crate::directory_permission::parse_anchor;

fn unavailable_candidate(error: FileError) -> bool {
    matches!(error, FileError::Denied | FileError::StaleReference | FileError::Unavailable | FileError::Conflict)
}

impl LocalFileManager {
    /// A finite projection of this member's current sparse List rules. Native
    /// work proves only selected ancestor metadata; no default drive discovery,
    /// sibling enumeration or browse reference issuance occurs.
    pub fn published_entries(&self, actor: &TrustedFileActor, request: &LocalFilePublishedEntriesRequest)
        -> Result<LocalFilePublishedEntriesPage, FileError> {
        self.check_actor(actor)?;
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        let snapshot = self.authorization.action_snapshot(actor)?.ok_or(FileError::Unavailable)?;
        let catalog = snapshot.list_candidates().ok_or(FileError::Unavailable)?;
        let anchors: Vec<_> = catalog.iter().flat_map(|root| root.directory_anchors.iter())
            .filter_map(|anchor| parse_anchor(anchor).ok().map(|(id, _)| id)).collect();
        let mut after = request.after.clone().unwrap_or_default();
        let mut last_emitted = None;
        let mut entries = Vec::new();
        let mut checks = Vec::new();
        let mut next_after = None;
        let mut scanned = 0;
        let mut observed = Vec::new();
        loop {
            let rows = self.store.directory_permission_page(&anchors, &after, request.page_size + 1)?;
            if rows.is_empty() { break; }
            let exhausted = rows.len() < usize::from(request.page_size + 1);
            let current_rows: BTreeMap<_, _> = rows.iter().cloned().map(|row| (row.0.clone(), row)).collect();
            for (key, candidate) in self.prepare_published_candidates(actor, rows)? {
                scanned += 1;
                after = key.clone();
                let Some((root, Some(binding), Some(bound))) = candidate else { continue; };
                let target = self.target(&root, &bound);
                if !catalog.iter().any(|entry| entry.root_id == target.root_id
                    && entry.security_generation == target.root_security_generation
                    && entry.definition_version == target.definition_version
                    && entry.directory_anchors.contains(&target.directory_anchor)) { continue; }
                if snapshot.decision(&target, ServerFileAction::List)? != ServerFileActionDecision::Allow { continue; }
                if self.has_visible_list_ancestor(snapshot.as_ref(), &root, &bound)? { continue; }
                let stamp = snapshot.authorize(&target, ServerFileAction::List)?;
                if entries.len() == usize::from(request.page_size) {
                    next_after = last_emitted.clone();
                    break;
                }
                observed.push(current_rows.get(&key).ok_or(FileError::StorageIntegrity)?.clone());
                last_emitted = Some(key.clone());
                checks.push((key, target, stamp));
                entries.push(LocalFilePublishedEntry {
                    selector: LocalFilePublishedEntrySelector::Directory { directory_anchor: binding.permission_anchor() },
                    display_name: publications::location(&binding)?.display_name,
                    availability: LocalFileAvailability::Unchecked,
                });
            }
            if next_after.is_some() || exhausted { break; }
            if scanned >= SCAN_LIMIT { return Err(FileError::LimitExceeded); }
        }
        let candidates: BTreeMap<_, _> = self.prepare_published_candidates(actor, observed)?.into_iter().collect();
        let current = self.authorization.action_snapshot(actor)?.ok_or(FileError::Unavailable)?;
        if snapshot.revision_key() != current.revision_key() { return Err(FileError::Conflict); }
        for (key, target, stamp) in checks {
            let Some(Some((root, _, Some(bound)))) = candidates.get(&key) else { return Err(FileError::Denied); };
            if self.target(root, bound) != target { return Err(FileError::StaleReference); }
            if current.authorize(&target, ServerFileAction::List)? != stamp { return Err(FileError::Conflict); }
        }
        Ok(LocalFilePublishedEntriesPage { entries, next_after })
    }

    fn has_visible_list_ancestor(&self, snapshot: &dyn LocalFileActionSnapshot, root: &RootBinding,
        bound: &BoundEntry) -> Result<bool, FileError> {
        let mut traversable = true;
        // An ancestor separated by NoGrant does not provide a navigable chain.
        for depth in (0..bound.path.len()).rev() {
            let mut ancestor = bound.clone(); ancestor.path.truncate(depth); ancestor.snapshot.directory = true;
            let decision = snapshot.decision(&self.target(root, &ancestor), ServerFileAction::List)?;
            if decision == ServerFileActionDecision::ExplicitDeny { return Ok(false); }
            if traversable && decision == ServerFileActionDecision::Allow { return Ok(true); }
            traversable &= decision == ServerFileActionDecision::Allow;
        }
        Ok(false)
    }

    pub(super) fn prepare_published_candidates(&self, actor: &TrustedFileActor,
        rows: Vec<(String, RootBinding, Option<DirectoryPublication>)>)
        -> Result<Vec<(String, Option<(RootBinding, Option<DirectoryPublication>, Option<BoundEntry>)>)>, FileError> {
        let order: Vec<_> = rows.iter().map(|row| row.0.clone()).collect();
        let mut result: BTreeMap<_, _> = order.iter().cloned().map(|key| (key, None)).collect();
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (key, root, binding) in rows {
            let Some(binding) = binding else { continue; };
            if root.source_kind != crate::RootSourceKind::MappedDrive || root.security_generation != binding.root_generation
                || !binding.confirmed() || !self.permission_current(&binding)? { continue; }
            let mut bound = publications::location(&binding)?.entry;
            bound.root_publication = None;
            groups.entry((root.root_id.clone(), root.security_generation)).or_default().push((key, root, binding, bound));
        }
        for mut group in groups.into_values() {
            let root = group[0].1.clone();
            if group.iter().any(|row| row.1 != root) { return Err(FileError::StaleReference); }
            let refs: Vec<_> = group.iter().map(|row| &row.3).collect();
            let facts = match self.current_permission_facts(actor, &root, &refs) {
                Ok(facts) => facts,
                Err(error) if unavailable_candidate(error) => continue,
                Err(error) => return Err(error),
            };
            let mut proved = Vec::new();
            for (key, root, binding, mut bound) in group.drain(..) {
                let qualified = (|| {
                    bound.directory_bindings = publications::bindings(&bound, &facts, true)?;
                    if self.target(&root, &bound).directory_anchor != binding.permission_anchor() {
                        return Err(FileError::StaleReference);
                    }
                    let directory = self.open_directory_after_binding_batch(actor, &root, &bound)?;
                    bound.snapshot = directory.snapshot()?.into();
                    Ok(())
                })();
                match qualified {
                    Ok(()) => proved.push((key, root, binding, bound)),
                    Err(error) if unavailable_candidate(error) => {},
                    Err(error) => return Err(error),
                }
            }
            if proved.is_empty() { continue; }
            let refs: Vec<_> = proved.iter().map(|row| &row.3).collect();
            let current = match self.current_permission_facts(actor, &root, &refs) {
                Ok(facts) => facts,
                Err(error) if unavailable_candidate(error) => continue,
                Err(error) => return Err(error),
            };
            for (key, root, binding, bound) in proved {
                if publications::bindings(&bound, &current, false)? == bound.directory_bindings
                    && self.permission_current(&binding)? {
                    result.insert(key, Some((root, Some(binding), Some(bound))));
                }
            }
        }
        order.into_iter().map(|key| Ok((key.clone(), result.remove(&key).ok_or(FileError::StorageIntegrity)?))).collect()
    }

    pub fn enter_published_entry(&self, actor: &TrustedFileActor, selector: &LocalFilePublishedEntrySelector, now: u64)
        -> Result<LocalFileEntryView, FileError> {
        selector.validate().map_err(|_| FileError::InvalidRequest)?;
        match selector {
            LocalFilePublishedEntrySelector::Root { .. } => Err(FileError::StaleReference),
            LocalFilePublishedEntrySelector::Directory { directory_anchor } =>
                self.enter_published_directory(actor, directory_anchor, now),
        }
    }
}
