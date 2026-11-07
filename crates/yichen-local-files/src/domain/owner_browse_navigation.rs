use super::*;

#[derive(Clone)]
struct EnteredDirectory<C> {
    component: Option<BoundComponent>,
    observed: StoredSnapshot,
    cap: C,
}

/// Only already-entered owner directories are retained. These capabilities are
/// not source, write, ACL, or transfer proof; their caller still checks the live
/// page, current source/root and private exclusions before and after native IO.
#[derive(Clone)]
pub(super) struct OwnerBrowseLineage<C = NativeDirectory> {
    root: RootBinding,
    entered: Vec<EnteredDirectory<C>>,
}

pub(super) struct OwnerBrowseInstall {
    pub scope: BrowseScope,
    pub expected_bookmark: Option<BoundEntry>,
    pub directory: OwnerBrowseLineage,
    pub bookmark: Option<(BoundEntry, String)>,
}

fn same_physical_root(expected: &RootBinding, current: &RootBinding) -> bool {
    expected.root_id == current.root_id
        && expected.security_generation == current.security_generation
        && expected.identity == current.identity
        && expected.host_path_utf16 == current.host_path_utf16
        && expected.trusted_source_utf16 == current.trusted_source_utf16
        && expected.network == current.network
        && expected.continuity == current.continuity
        && expected.source_kind == current.source_kind
}

fn same_entered_entity(expected: StoredSnapshot, actual: StoredSnapshot) -> bool {
    expected.directory
        && actual.directory
        && expected.identity == actual.identity
        && expected.creation_time == actual.creation_time
}

fn selected_child_matches(
    component: &BoundComponent,
    listed: StoredSnapshot,
    actual: StoredSnapshot,
) -> bool {
    if component.identity != listed.identity || !same_entered_entity(listed, actual) {
        return false;
    }
    match component.creation_time {
        Some(birth) => birth > 0 && listed.creation_time == birth,
        // A new physical browse uses the exact raw value seen on this page.
        // None never matches an arbitrary current birth or supplies shared proof.
        None => listed.creation_time <= 0,
    }
}

impl<C> OwnerBrowseLineage<C> {
    /// Seed only from an existing strict open, never by reopening an unknown
    /// route. The opened vector is root followed by every actually opened child.
    pub(super) fn from_strict_open(
        actor: &TrustedFileActor,
        root: &RootBinding,
        entry: &BoundEntry,
        opened: Vec<(C, StoredSnapshot)>,
    ) -> Result<Self, FileError> {
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        if entry.root_id != root.root_id || entry.generation != root.security_generation {
            return Err(FileError::StaleReference);
        }
        if opened.len()
            != entry
                .path
                .len()
                .checked_add(1)
                .ok_or(FileError::LimitExceeded)?
        {
            return Err(FileError::StorageIntegrity);
        }
        let mut opened = opened.into_iter();
        let (cap, observed) = opened.next().ok_or(FileError::StorageIntegrity)?;
        if !observed.directory || observed.identity != root.identity {
            return Err(FileError::StaleReference);
        }
        if root.continuity.as_ref().is_some_and(|proof| {
            proof.directories.first().is_none_or(|first| {
                first.identity != observed.identity
                    || first.creation_time <= 0
                    || first.creation_time != observed.creation_time
            })
        }) {
            return Err(FileError::StaleReference);
        }
        let mut entered = Vec::with_capacity(entry.path.len() + 1);
        entered.push(EnteredDirectory {
            component: None,
            observed,
            cap,
        });
        for (component, (cap, observed)) in entry.path.iter().zip(opened) {
            if !observed.directory
                || component.identity != observed.identity
                || component
                    .creation_time
                    .is_none_or(|birth| birth <= 0 || birth != observed.creation_time)
            {
                return Err(FileError::StaleReference);
            }
            entered.push(EnteredDirectory {
                component: Some(component.clone()),
                observed,
                cap,
            });
        }
        let lineage = Self {
            root: root.clone(),
            entered,
        };
        lineage.check_entry(root, entry)?;
        Ok(lineage)
    }

    pub(super) fn check_entry(
        &self,
        root: &RootBinding,
        entry: &BoundEntry,
    ) -> Result<(), FileError> {
        if !same_physical_root(&self.root, root)
            || entry.root_id != root.root_id
            || entry.generation != root.security_generation
            || self.entered.len()
                != entry
                    .path
                    .len()
                    .checked_add(1)
                    .ok_or(FileError::LimitExceeded)?
            || self
                .entered
                .iter()
                .skip(1)
                .zip(&entry.path)
                .any(|(entered, component)| entered.component.as_ref() != Some(component))
            || !same_entered_entity(self.current_observation()?, entry.snapshot)
        {
            return Err(FileError::StaleReference);
        }
        Ok(())
    }

    pub(super) fn check_current(
        &self,
        root: &RootBinding,
        entry: &BoundEntry,
        actual: StoredSnapshot,
    ) -> Result<(), FileError> {
        self.check_entry(root, entry)?;
        if !same_entered_entity(self.current_observation()?, actual) {
            return Err(FileError::StaleReference);
        }
        Ok(())
    }

    pub(super) fn current_cap(&self) -> Result<&C, FileError> {
        self.entered
            .last()
            .map(|entered| &entered.cap)
            .ok_or(FileError::StorageIntegrity)
    }

    pub(super) fn root_cap(&self) -> Result<&C, FileError> {
        self.entered
            .first()
            .map(|entered| &entered.cap)
            .ok_or(FileError::StorageIntegrity)
    }

    pub(super) fn parent_cap(&self) -> Result<&C, FileError> {
        let index = self
            .entered
            .len()
            .checked_sub(2)
            .ok_or(FileError::NotFound)?;
        Ok(&self.entered[index].cap)
    }

    pub(super) fn visited(&self) -> impl Iterator<Item = (Option<&BoundComponent>, &C, StoredSnapshot)> {
        self.entered.iter().map(|entered| (entered.component.as_ref(), &entered.cap, entered.observed))
    }

    pub(super) fn selected_component<'a>(
        &self, root: &RootBinding, current: &BoundEntry, selected: &'a BoundEntry,
    ) -> Result<&'a BoundComponent, FileError> {
        self.check_entry(root, current)?;
        if selected.root_id != current.root_id || selected.generation != current.generation
            || selected.path.len() != current.path.len().checked_add(1).ok_or(FileError::LimitExceeded)?
            || !selected.path.starts_with(&current.path) {
            return Err(FileError::StaleReference);
        }
        let component = selected.path.last().ok_or(FileError::StorageIntegrity)?;
        if !selected_child_matches(component, selected.snapshot, selected.snapshot) {
            return Err(FileError::StaleReference);
        }
        Ok(component)
    }

    fn current_observation(&self) -> Result<StoredSnapshot, FileError> {
        self.entered
            .last()
            .map(|entered| entered.observed)
            .ok_or(FileError::StorageIntegrity)
    }

    /// All wrappers are rebound before the original registry page CAS. Any
    /// bridge failure drops this attempt, leaving the original lineage intact.
    pub(super) fn rebind(
        &self,
        mut bridge: impl FnMut(&C) -> Result<C, FileError>,
    ) -> Result<Self, FileError> {
        let mut entered = Vec::with_capacity(self.entered.len());
        for directory in &self.entered {
            entered.push(EnteredDirectory {
                component: directory.component.clone(),
                observed: directory.observed,
                cap: bridge(&directory.cap)?,
            });
        }
        Ok(Self {
            root: self.root.clone(),
            entered,
        })
    }

    pub(super) fn entry(&self, snapshot: StoredSnapshot) -> Result<BoundEntry, FileError> {
        if !same_entered_entity(self.current_observation()?, snapshot) {
            return Err(FileError::StaleReference);
        }
        let path = self
            .entered
            .iter()
            .skip(1)
            .map(|entered| entered.component.clone().ok_or(FileError::StorageIntegrity))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(BoundEntry {
            root_id: self.root.root_id.clone(),
            generation: self.root.security_generation,
            path,
            snapshot,
            directory_bindings: BTreeMap::new(),
            root_publication: None,
        })
    }
}

impl<C: Clone> OwnerBrowseLineage<C> {
    pub(super) fn clicked_child(
        &self,
        actor: &TrustedFileActor,
        root: &RootBinding,
        current: &BoundEntry,
        selected: &BoundEntry,
        cap: C,
        actual: StoredSnapshot,
    ) -> Result<(Self, BoundEntry), FileError> {
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        let component = self.selected_component(root, current, selected)?;
        if !selected_child_matches(component, selected.snapshot, actual) {
            return Err(FileError::StaleReference);
        }
        let mut next = self.clone();
        next.entered.push(EnteredDirectory {
            component: Some(component.clone()),
            observed: actual,
            cap,
        });
        let entry = next.entry(actual)?;
        Ok((next, entry))
    }

    pub(super) fn refreshed(
        &self,
        root: &RootBinding,
        current: &BoundEntry,
        actual: StoredSnapshot,
    ) -> Result<(Self, BoundEntry), FileError> {
        self.check_current(root, current, actual)?;
        let mut next = self.clone();
        next.entered
            .last_mut()
            .ok_or(FileError::StorageIntegrity)?
            .observed = actual;
        let entry = next.entry(actual)?;
        Ok((next, entry))
    }

    pub(super) fn parent(
        &self,
        root: &RootBinding,
        current: &BoundEntry,
        actual_current: StoredSnapshot,
        actual_parent: StoredSnapshot,
    ) -> Result<(Self, BoundEntry), FileError> {
        self.check_current(root, current, actual_current)?;
        if self.entered.len() < 2 {
            return Err(FileError::NotFound);
        }
        let mut next = self.clone();
        next.entered.pop();
        let parent = next.entered.last_mut().ok_or(FileError::StorageIntegrity)?;
        if !same_entered_entity(parent.observed, actual_parent) {
            return Err(FileError::StaleReference);
        }
        parent.observed = actual_parent;
        let entry = next.entry(actual_parent)?;
        Ok((next, entry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> TrustedFileActor {
        TrustedFileActor::LocalOwner {
            owner_id: "owner".into(),
            personal_workspace_id: "personal".into(),
            device_id: "device".into(),
        }
    }
    fn member() -> TrustedFileActor {
        TrustedFileActor::ServerMember {
            workspace_id: "shared".into(),
            session_id: "session".into(),
            member_id: "member".into(),
            device_id: "device".into(),
            connection_epoch: 1,
        }
    }
    fn snapshot(id: u8, birth: i64) -> StoredSnapshot {
        StoredSnapshot {
            identity: StoredIdentity::WindowsFileId128 {
                volume: 1,
                file_id: [id; 16],
            },
            directory: true,
            length: 0,
            creation_time: birth,
            last_write_time: 2,
            change_time: 3,
            attributes: 0x10,
        }
    }
    fn root() -> RootBinding {
        RootBinding {
            root_id: "root".into(),
            label: "drive".into(),
            host_path_utf16: vec![73, 58, 92],
            trusted_source_utf16: vec![73, 58, 92],
            network: false,
            identity: snapshot(1, 1).identity,
            security_generation: 1,
            definition_version: 1,
            published: false,
            shared_display_name: None,
            publication_epoch: 0,
            pending_publication: None,
            private_control: None,
            continuity: None,
            identity_quarantine: None,
            source_kind: crate::RootSourceKind::MappedDrive,
        }
    }
    fn root_entry() -> BoundEntry {
        BoundEntry {
            root_id: "root".into(),
            generation: 1,
            path: Vec::new(),
            snapshot: snapshot(1, 1),
            directory_bindings: BTreeMap::new(),
            root_publication: None,
        }
    }
    fn listed_child(parent: &BoundEntry, name: u16, actual: StoredSnapshot) -> BoundEntry {
        let mut child = parent.clone();
        child.path.push(BoundComponent {
            name: vec![name],
            identity: actual.identity,
            creation_time: (actual.creation_time > 0).then_some(actual.creation_time),
        });
        child.snapshot = actual;
        child
    }
    fn root_lineage() -> OwnerBrowseLineage<u8> {
        OwnerBrowseLineage::from_strict_open(
            &owner(),
            &root(),
            &root_entry(),
            vec![(1, snapshot(1, 1))],
        )
        .unwrap()
    }

    #[test]
    fn owner_current_page_unknown_birth_is_exact_click_proof_not_a_wildcard() {
        let original = root_lineage();
        for birth in [0, -1] {
            let child = listed_child(&root_entry(), 97, snapshot(2, birth));
            let (entered, current) = original
                .clicked_child(&owner(), &root(), &root_entry(), &child, 2, child.snapshot)
                .unwrap();
            assert_eq!(*entered.current_cap().unwrap(), 2);
            assert_eq!(current.path.last().unwrap().creation_time, None);
            assert_eq!(current.snapshot.creation_time, birth);
            assert!(current.directory_bindings.is_empty());
            assert!(current.root_publication.is_none());
            for different in [snapshot(2, birth - 1), snapshot(2, 1), snapshot(3, birth)] {
                assert!(matches!(
                    original.clicked_child(&owner(), &root(), &root_entry(), &child, 9, different),
                    Err(FileError::StaleReference)
                ));
            }
            assert!(matches!(
                original.clicked_child(
                    &member(),
                    &root(),
                    &root_entry(),
                    &child,
                    9,
                    child.snapshot
                ),
                Err(FileError::Denied)
            ));
        }
        assert!(matches!(
            OwnerBrowseLineage::from_strict_open(
                &member(),
                &root(),
                &root_entry(),
                vec![(1, snapshot(1, 1))]
            ),
            Err(FileError::Denied)
        ));
        assert_eq!(original.entered.len(), 1);
    }

    #[test]
    fn owner_known_birth_and_unknown_ancestor_do_not_relax_strict_seed() {
        let original = root_lineage();
        let known = listed_child(&root_entry(), 97, snapshot(2, 10));
        assert!(matches!(
            original.clicked_child(&owner(), &root(), &root_entry(), &known, 2, snapshot(2, 0)),
            Err(FileError::StaleReference)
        ));
        let unknown = listed_child(&root_entry(), 97, snapshot(2, 0));
        assert!(matches!(
            OwnerBrowseLineage::from_strict_open(
                &owner(),
                &root(),
                &unknown,
                vec![(1, snapshot(1, 1)), (2, unknown.snapshot)]
            ),
            Err(FileError::StaleReference)
        ));
        let (entered, current) = original
            .clicked_child(
                &owner(),
                &root(),
                &root_entry(),
                &unknown,
                2,
                unknown.snapshot,
            )
            .unwrap();
        let child = listed_child(&current, 98, snapshot(3, 20));
        let (next, current) = entered
            .clicked_child(&owner(), &root(), &current, &child, 3, child.snapshot)
            .unwrap();
        assert_eq!(next.entered.len(), 3);
        assert_eq!(current.path[0].creation_time, None);
        assert_eq!(current.path[1].creation_time, Some(20));
        assert_eq!(*next.root_cap().unwrap(), 1);
    }

    #[test]
    fn observed_id64_directory_navigation_installs_actual_snapshot_after_identity_and_birth_check() {
        let mut bound_root = root();
        bound_root.network = true;
        bound_root.identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 1 };
        let mut parent = root_entry();
        parent.snapshot.identity = bound_root.identity;
        let original = OwnerBrowseLineage::from_strict_open(&owner(), &bound_root, &parent,
            vec![(1u8, parent.snapshot)]).unwrap();
        let mut listed = snapshot(2, 10);
        listed.identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 2 };
        let selected = listed_child(&parent, 97, listed);
        let mut actual = listed;
        actual.length = 4096;
        actual.last_write_time += 1;
        actual.change_time += 1;
        let (next, current) = original.clicked_child(&owner(), &bound_root, &parent, &selected, 2, actual).unwrap();
        assert_eq!(current.snapshot, actual, "directory enum EOF is not the real held version");
        assert_eq!(*next.current_cap().unwrap(), 2);
        actual.creation_time += 1;
        assert!(matches!(original.clicked_child(&owner(), &bound_root, &parent, &selected, 3, actual),
            Err(FileError::StaleReference)));
        actual = listed;
        actual.identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 3 };
        assert!(matches!(original.clicked_child(&owner(), &bound_root, &parent, &selected, 3, actual),
            Err(FileError::StaleReference)));
    }

    #[test]
    fn owner_lineage_refresh_and_parent_keep_entered_caps_and_exact_raw_snapshots() {
        let first = listed_child(&root_entry(), 97, snapshot(2, 0));
        let (entered, current) = root_lineage()
            .clicked_child(&owner(), &root(), &root_entry(), &first, 2, first.snapshot)
            .unwrap();
        let child = listed_child(&current, 98, snapshot(3, 20));
        let (entered, current) = entered
            .clicked_child(&owner(), &root(), &current, &child, 3, child.snapshot)
            .unwrap();
        let mut changed = current.snapshot;
        changed.last_write_time += 1;
        let (refreshed, refreshed_entry) = entered.refreshed(&root(), &current, changed).unwrap();
        assert_eq!(*refreshed.current_cap().unwrap(), 3);
        assert_eq!(*refreshed.parent_cap().unwrap(), 2);
        let (parent, parent_entry) = refreshed
            .parent(&root(), &refreshed_entry, changed, first.snapshot)
            .unwrap();
        assert_eq!(parent.entered.len(), 2);
        assert_eq!(*parent.current_cap().unwrap(), 2);
        assert_eq!(parent_entry.path, first.path);
        assert_eq!(parent_entry.snapshot.creation_time, 0);
        assert!(matches!(
            parent.refreshed(&root(), &parent_entry, snapshot(2, 1)),
            Err(FileError::StaleReference)
        ));
        assert!(matches!(
            refreshed.parent(&root(), &refreshed_entry, snapshot(3, 0), first.snapshot),
            Err(FileError::StaleReference)
        ));
        assert!(matches!(
            refreshed.parent(&root(), &refreshed_entry, changed, snapshot(2, -1)),
            Err(FileError::StaleReference)
        ));
        let (top, entry) = parent
            .parent(
                &root(),
                &parent_entry,
                first.snapshot,
                root_entry().snapshot,
            )
            .unwrap();
        assert!(entry.path.is_empty());
        assert_eq!(top.entered.len(), 1);
        assert!(matches!(top.parent_cap(), Err(FileError::NotFound)));
    }

    #[test]
    fn owner_lineage_rebinding_is_all_or_nothing_and_root_scoped() {
        let first = listed_child(&root_entry(), 97, snapshot(2, 0));
        let (entered, current) = root_lineage()
            .clicked_child(&owner(), &root(), &root_entry(), &first, 2, first.snapshot)
            .unwrap();
        let mut visited = Vec::new();
        assert!(matches!(
            entered.rebind(|cap| {
                visited.push(*cap);
                if *cap == 2 {
                    Err(FileError::Unavailable)
                } else {
                    Ok(*cap + 10)
                }
            }),
            Err(FileError::Unavailable)
        ));
        assert_eq!(visited, vec![1, 2]);
        assert_eq!(*entered.root_cap().unwrap(), 1);
        assert_eq!(*entered.current_cap().unwrap(), 2);
        let next = entered.rebind(|cap| Ok(*cap + 10)).unwrap();
        assert_eq!(*next.root_cap().unwrap(), 11);
        assert_eq!(*next.current_cap().unwrap(), 12);
        assert_eq!(next.entry(current.snapshot).unwrap(), current);
        for field in 0..6 {
            let mut changed = root();
            match field {
                0 => changed.security_generation += 1,
                1 => changed.trusted_source_utf16.push(120),
                2 => changed.host_path_utf16.push(120),
                3 => changed.identity = snapshot(9, 1).identity,
                4 => changed.network = true,
                _ => changed.source_kind = crate::RootSourceKind::LegacySubtree,
            }
            assert_eq!(
                next.check_entry(&changed, &current),
                Err(FileError::StaleReference)
            );
        }
        let mut presentation = root();
        presentation.label = "renamed".into();
        presentation.published = true;
        presentation.publication_epoch = 7;
        presentation.definition_version += 1;
        assert!(next.check_entry(&presentation, &current).is_ok());
    }

    #[test]
    fn owner_lineage_rejects_foreign_routes_and_releases_only_failed_attempt_caps() {
        let root_cap = Arc::new(1);
        let root_weak = Arc::downgrade(&root_cap);
        let original = OwnerBrowseLineage::from_strict_open(
            &owner(),
            &root(),
            &root_entry(),
            vec![(root_cap, snapshot(1, 1))],
        )
        .unwrap();
        let child = listed_child(&root_entry(), 97, snapshot(2, 0));
        let failed_cap = Arc::new(2);
        let failed_weak = Arc::downgrade(&failed_cap);
        let mut foreign = child.clone();
        foreign.root_id = "other".into();
        assert!(matches!(
            original.clicked_child(
                &owner(),
                &root(),
                &root_entry(),
                &foreign,
                failed_cap,
                child.snapshot
            ),
            Err(FileError::StaleReference)
        ));
        assert!(failed_weak.upgrade().is_none());
        assert!(root_weak.upgrade().is_some());
        let (entered, current) = original
            .clicked_child(
                &owner(),
                &root(),
                &root_entry(),
                &child,
                Arc::new(2),
                child.snapshot,
            )
            .unwrap();
        let mut foreign_child = listed_child(&current, 98, snapshot(3, 20));
        foreign_child.path[0].name = vec![120];
        assert!(matches!(
            entered.clicked_child(
                &owner(),
                &root(),
                &current,
                &foreign_child,
                Arc::new(3),
                foreign_child.snapshot
            ),
            Err(FileError::StaleReference)
        ));
        assert!(matches!(
            entered.clicked_child(
                &owner(),
                &root(),
                &current,
                &current,
                Arc::new(2),
                current.snapshot
            ),
            Err(FileError::StaleReference)
        ));
        drop(entered);
        assert!(root_weak.upgrade().is_some());
        drop(original);
        assert!(root_weak.upgrade().is_none());
    }
}
