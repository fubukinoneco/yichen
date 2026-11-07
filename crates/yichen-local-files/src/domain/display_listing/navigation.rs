use super::*;
use crate::domain::browse_views::BrowseDirectoryReplacement;

fn selected_directory(selector: &DisplaySelector, parent: &BoundEntry) -> Result<BoundEntry, FileError> {
    let name = selector.name.as_ref().ok_or(FileError::InvalidRequest)?;
    if name.is_empty() || name.len() > 255 || name.as_slice() == [46] || name.as_slice() == [46, 46]
        || name.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92))
    {
        return Err(FileError::InvalidRequest);
    }
    if !selector.observed.directory || selector.observed.attributes & 0x400 != 0 {
        return Err(FileError::Denied);
    }
    if !same_entity(selector.parent, parent.snapshot) || selector.observed.creation_time <= 0
        || selector.observed.identity.volume() != parent.snapshot.identity.volume()
        || selector.observed.identity.scheme() != parent.snapshot.identity.scheme()
        || parent.path.iter().any(|component| component.creation_time.is_none_or(|birth| birth <= 0))
    {
        return Err(FileError::StaleReference);
    }
    let mut entry = parent.clone();
    entry.path.push(BoundComponent { name: name.clone(), identity: selector.observed.identity,
        creation_time: Some(selector.observed.creation_time) });
    entry.snapshot = selector.observed;
    entry.directory_bindings.clear();
    entry.root_publication = None;
    Ok(entry)
}

impl LocalFileManager {
    /// A signed current-page child selects the same directory for reading only.
    /// Its historical version is never promoted into mutation qualification.
    pub fn navigate_display_directory(&self, actor: &TrustedFileActor, view: &LocalFileViewLease,
        selector: &str, now: u64) -> Result<LocalFileViewDirectory, FileError> {
        self.navigate_display_directory_traced(actor, view, selector, now, |_| {})
    }

    pub fn navigate_display_directory_traced(&self, actor: &TrustedFileActor, view: &LocalFileViewLease,
        selector: &str, now: u64, mut checkpoint: impl FnMut(&'static str))
        -> Result<LocalFileViewDirectory, FileError> {
        checkpoint("actor");
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        checkpoint("view");
        let (scope, read) = self.browse_scope(actor, view, now)?;
        checkpoint("selector_signature");
        let selector = verify_selector(&self.display_signing_key, &actor.binding(), selector)?;
        checkpoint("selector_context");
        let (bookmark, lineage, _) = self.owner_browse_state(actor, &scope, now)?;
        let mut parent = bookmark.ok_or(FileError::StaleReference)?;
        let directory_ref = {
            let registry = self.registry.lock().map_err(|_| FileError::Unavailable)?;
            registry.check_browse_bookmark(&actor.binding(), &scope, Some(&parent), now)?;
            registry.display_directories.get(&scope.view_ref).filter(|row| row.scope == scope)
                .map(|row| row.directory_ref.clone()).ok_or(FileError::StaleReference)?
        };
        check_selector_context(&selector, &scope, &directory_ref, parent.snapshot)?;
        let selected = selected_directory(&selector, &parent)?;
        let root = self.root(&parent.root_id)?;
        if root.network { return Err(FileError::Denied); }
        self.check_published(actor, &root)?;
        self.check_directory_bindings(actor, &parent)?;
        self.check_directory_bindings(actor, &selected)?;
        let lineage = lineage.ok_or(FileError::StaleReference)?;
        lineage.check_entry(&root, &parent)?;
        let component = lineage.selected_component(&root, &parent, &selected)?.clone();
        let exclusions = self.private_exclusions()?;
        Self::assert_owner_browse_public_name(&exclusions, parent.snapshot, &component.name)?;
        Self::assert_public_entity(&exclusions, &selected.snapshot)?;
        if root.private_control.as_ref().is_some_and(|private|
            private.identity == component.identity || private.name_utf16 == component.name)
        {
            return Err(FileError::Denied);
        }
        checkpoint("preauth");
        let policy = self.authorization.action_snapshot(actor)?;
        let parent_target = self.target(&root, &parent);
        let target = self.target(&root, &selected);
        let parent_stamp = self.authorize_in_snapshot(policy.as_deref(), actor, &parent_target, ServerFileAction::List)?;
        let stamp = self.authorize_in_snapshot(policy.as_deref(), actor, &target, ServerFileAction::List)?;
        checkpoint("parent_lineage");
        parent.snapshot = self.validate_owner_browse_lineage(actor, &scope, Some(&parent), &parent,
            &lineage, read.as_ref(), now)?;
        checkpoint("child_open");
        let child = lineage.current_cap()?.open_directory(&OsString::from_wide(&component.name))?;
        let actual: StoredSnapshot = child.snapshot()?.into();
        checkpoint("child_identity");
        Self::assert_public_entity(&exclusions, &actual)?;
        if actual.attributes & 0x400 != 0 { return Err(FileError::Denied); }
        let (next, entry) = lineage.clicked_child(actor, &root, &parent, &selected, child, actual)?;
        checkpoint("parent_lineage_after");
        self.validate_owner_browse_lineage(actor, &scope, Some(&parent), &parent, &lineage, read.as_ref(), now)?;
        self.validate_owner_browse_lineage(actor, &scope, Some(&parent), &entry, &next, read.as_ref(), now)?;
        checkpoint("postauth");
        self.recheck_entry_batch(actor, &[&parent, &entry])?;
        self.recheck_snapshot(policy.as_deref(), actor, &parent_target, ServerFileAction::List, parent_stamp)?;
        self.recheck_snapshot(policy.as_deref(), actor, &target, ServerFileAction::List, stamp)?;
        checkpoint("page_cas");
        let result = self.replace_directory_browse_page(actor, entry,
            display_name(&OsString::from_wide(&component.name)), &scope,
            Some(BrowseDirectoryReplacement { expected_bookmark: Some(parent), directory: next }), now)?;
        checkpoint("installed");
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection() -> (DisplaySelector, BoundEntry) {
        let snapshot = StoredSnapshot { identity: StoredIdentity::WindowsFileId128 { volume: 7, file_id: [1; 16] },
            directory: true, length: 0, creation_time: 10, last_write_time: 20, change_time: 30, attributes: 0x10 };
        let parent = BoundEntry { root_id: "root".into(), generation: 2, path: Vec::new(), snapshot,
            directory_bindings: BTreeMap::new(), root_publication: None };
        let mut observed = snapshot;
        observed.identity = StoredIdentity::WindowsFileId128 { volume: 7, file_id: [2; 16] };
        (DisplaySelector { view_ref: "a".repeat(64), page_generation: 1, directory_ref: "b".repeat(64),
            parent: snapshot, name: Some("child".encode_utf16().collect()), observed }, parent)
    }

    #[test]
    fn display_navigation_selects_only_a_known_positive_birth_child_not_parent_file_or_path() {
        let (selector, parent) = selection();
        let child = selected_directory(&selector, &parent).unwrap();
        assert_eq!(child.path.len(), 1);
        assert_eq!(child.path[0].identity, selector.observed.identity);
        assert_eq!(child.path[0].creation_time, Some(selector.observed.creation_time));
        for name in [None, Some(Vec::new()), Some(vec![46]), Some(vec![46, 46]), Some(vec![92]), Some(vec![47]), Some(vec![58]), Some(vec![0]), Some(vec![97; 256])] {
            let (mut selector, _) = selection(); selector.name = name;
            assert_eq!(selected_directory(&selector, &parent).err(), Some(FileError::InvalidRequest));
        }
        for variant in 0..5 {
            let (mut selector, _) = selection();
            match variant {
                0 => selector.observed.directory = false,
                1 => selector.observed.attributes |= 0x400,
                2 => selector.observed.creation_time = 0,
                3 => selector.parent.creation_time += 1,
                _ => selector.observed.identity = StoredIdentity::WindowsFileId128 { volume: 8, file_id: [2; 16] },
            }
            assert!(selected_directory(&selector, &parent).is_err());
        }
        let (mut selector, mut parent) = selection();
        selector.name = Some(vec![0xd800, 97]);
        assert!(selected_directory(&selector, &parent).is_ok(), "existing UTF-16 components are not new-name policy");
        parent.path.push(BoundComponent { name: vec![112], identity: parent.snapshot.identity, creation_time: None });
        assert_eq!(selected_directory(&selector, &parent).err(), Some(FileError::StaleReference));
    }

    #[test]
    fn display_navigation_keeps_observation_for_strict_qualification_and_binds_exact_page() {
        let (selector, parent) = selection();
        let child = selected_directory(&selector, &parent).unwrap();
        let mut fresh = child.snapshot;
        fresh.last_write_time += 1;
        fresh.change_time += 1;
        assert!(same_entity(selector.observed, fresh));
        assert!(!matches_display_qualification(selector.observed, fresh));
        assert_eq!(version_mismatch_checkpoint(selector.observed, fresh), "version_last_write");
        let scope = BrowseScope { view_ref: selector.view_ref.clone(), page_generation: selector.page_generation };
        assert!(check_selector_context(&selector, &scope, &selector.directory_ref, parent.snapshot).is_ok());
        let mut next = scope.clone(); next.page_generation += 1;
        assert_eq!(check_selector_context(&selector, &next, &selector.directory_ref, parent.snapshot), Err(FileError::StaleReference));
    }

    #[test]
    fn display_version_checkpoints_expose_only_the_first_fixed_difference_category() {
        let (selector, _) = selection();
        let observed = selector.observed;
        for (field, category) in [(0, "version_identity"), (1, "version_birth"), (2, "version_type"),
            (3, "version_last_write"), (4, "version_change"), (5, "version_attributes")] {
            let mut actual = observed;
            match field {
                0 => actual.identity = StoredIdentity::WindowsFileId128 { volume: 7, file_id: [3; 16] },
                1 => actual.creation_time += 1,
                2 => actual.directory = false,
                3 => actual.last_write_time += 1,
                4 => actual.change_time += 1,
                _ => actual.attributes ^= 1,
            }
            assert_eq!(version_mismatch_checkpoint(observed, actual), category);
            assert!(!matches_display_qualification(observed, actual));
        }
        let mut file = observed; file.directory = false; file.attributes = 0x20;
        let mut changed = file; changed.length += 1;
        assert_eq!(version_mismatch_checkpoint(file, changed), "version_length");
        let mut directory_eof = observed; directory_eof.length += 4096;
        assert!(matches_display_qualification(observed, directory_eof));
        assert_eq!(version_mismatch_checkpoint(observed, directory_eof), "observed_version");
    }
}
