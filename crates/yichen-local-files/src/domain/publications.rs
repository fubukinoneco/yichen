use super::*;
use crate::directory_publication::DirectoryPublication;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DirectoryBindingStamp {
    anchor_id: String,
    publication_epoch: u64,
    location_revision: u64,
    published: bool,
    confirmed: bool,
    #[serde(default = "initial_sharing_revision")]
    sharing_revision: u64,
    #[serde(default)]
    permission_binding_version: u16,
}
fn initial_sharing_revision() -> u64 { 1 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RootPublicationStamp {
    publication_epoch: u64,
}
impl RootPublicationStamp {
    #[cfg(test)]
    pub(super) fn capture(root: &RootBinding) -> Result<Self, FileError> {
        if !root.shared_confirmed() { return Err(FileError::Denied); }
        Ok(Self { publication_epoch: root.publication_epoch })
    }
}
pub(super) fn check_root_publication(actor: &TrustedFileActor, _root: &RootBinding, entry: &BoundEntry)
    -> Result<(), FileError> {
    if !actor.is_local_owner() && entry.root_publication.is_some() {
        return Err(FileError::StaleReference);
    }
    Ok(())
}
#[derive(Serialize, Deserialize)]
pub(super) struct DirectoryLocation {
    pub(super) version: u16,
    pub(super) entry: BoundEntry,
    pub(super) display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) registered_sequence: Option<u64>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct DirectoryIdentity {
    pub(super) version: u16,
    pub(super) identity: StoredIdentity,
    pub(super) creation_time: i64,
}

pub(super) fn physical_key(component: &BoundComponent) -> Option<String> {
    let birth = component.creation_time.filter(|birth| *birth > 0)?;
    let value = serde_json::to_vec(&(component.identity, birth)).ok()?;
    Some(hex(&Sha256::digest(value)))
}
fn directory_components(entry: &BoundEntry) -> &[BoundComponent] {
    &entry.path[..entry.path.len().saturating_sub(usize::from(!entry.snapshot.directory))]
}
#[cfg(test)]
fn keys(entries: &[&BoundEntry]) -> Vec<String> {
    entries.iter().flat_map(|entry| directory_components(entry).iter().filter_map(physical_key))
        .collect::<BTreeSet<_>>().into_iter().collect()
}
pub(super) fn bound_anchor(root: &RootBinding, entry: &BoundEntry, component: &BoundComponent) -> String {
    anchor_with_bindings(root, &entry.directory_bindings, component)
}
fn anchor_with_bindings(root: &RootBinding, stamps: &BTreeMap<String, DirectoryBindingStamp>,
    component: &BoundComponent) -> String {
    physical_key(component).and_then(|key| stamps.get(&key))
        .filter(|stamp| stamp.permission_binding_version == 1)
        .map_or_else(|| component_anchor(root, component), |stamp| format!("loc:{}:{:016x}", stamp.anchor_id, stamp.location_revision))
}
fn authorization_root_component(root: &RootBinding) -> BoundComponent {
    BoundComponent { name: Vec::new(), identity: root.identity,
        creation_time: root.continuity.as_ref().and_then(|proof| proof.directories.first().map(|part| part.creation_time)) }
}
pub(super) fn root_bound_anchor(root: &RootBinding, entry: &BoundEntry) -> String {
    bound_anchor(root, entry, &authorization_root_component(root))
}
fn directory_route_target(root: &RootBinding, path: &[BoundComponent], stamps: &BTreeMap<String, DirectoryBindingStamp>)
    -> FileAuthorizationTarget {
    let root_anchor = anchor_with_bindings(root, stamps, &authorization_root_component(root));
    let mut ancestors: BTreeSet<_> = std::iter::once(root_anchor.clone())
        .chain(path.iter().map(|part| anchor_with_bindings(root, stamps, part))).collect();
    let directory_anchor = path.last().map_or(root_anchor, |part| anchor_with_bindings(root, stamps, part));
    ancestors.remove(&directory_anchor);
    FileAuthorizationTarget { root_id: root.root_id.clone(), root_security_generation: root.security_generation,
        definition_version: root.definition_version, directory_anchor, ancestor_anchors: ancestors }
}
pub(super) fn parent_authorization_target(root: &RootBinding, entry: &BoundEntry) -> Result<FileAuthorizationTarget, FileError> {
    if !entry.snapshot.directory || entry.path.is_empty() { return Err(FileError::Denied); }
    Ok(directory_route_target(root, &entry.path[..entry.path.len() - 1], &entry.directory_bindings))
}
pub(super) fn location(publication: &DirectoryPublication) -> Result<DirectoryLocation, FileError> {
    let location: DirectoryLocation = serde_json::from_value(publication.location_json.clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    let binding: DirectoryIdentity = serde_json::from_value(publication.binding_json.clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    let root_component = BoundComponent { name: Vec::new(), identity: location.entry.snapshot.identity,
        creation_time: Some(location.entry.snapshot.creation_time) };
    let component = location.entry.path.last().unwrap_or(&root_component);
    if location.version != 1 || binding.version != 1 || binding.creation_time <= 0
        || location.entry.root_id != publication.root_id || location.entry.generation != publication.root_generation
        || !location.entry.snapshot.directory || component.identity != binding.identity
        || location.entry.snapshot.identity != binding.identity || location.entry.snapshot.creation_time != binding.creation_time
        || component.creation_time != Some(binding.creation_time)
        || location.entry.path.iter().any(|component| component.creation_time.is_none_or(|birth| birth <= 0))
        || physical_key(component).as_ref() != Some(&publication.physical_key)
        || (publication.permission_binding_version == 1
            && publication.permission_path_key.as_ref() != Some(&directory_binding::path_key(&location.entry.path)?))
        || location.registered_sequence.is_some_and(|sequence| sequence == 0 || sequence > i64::MAX as u64)
        || location.display_name.trim().is_empty() || location.display_name.chars().count() > 128
        || location.display_name.chars().any(char::is_control)
    { return Err(FileError::StorageIntegrity); }
    Ok(location)
}
pub(super) fn bindings(entry: &BoundEntry, facts: &BTreeMap<String, DirectoryPublication>, remote: bool)
    -> Result<BTreeMap<String, DirectoryBindingStamp>, FileError> {
    bindings_for_directory_path(directory_components(entry), facts, remote)
}
pub(super) fn bindings_for_directory_path(path: &[BoundComponent], facts: &BTreeMap<String, DirectoryPublication>, remote: bool)
    -> Result<BTreeMap<String, DirectoryBindingStamp>, FileError> {
    let mut stamps = BTreeMap::new();
    for (key, publication) in facts {
        if publication.permission_binding_version != 1 || publication.permission_retired_at.is_some() { continue; }
        let stored = location(publication)?;
        if !stored.entry.path.is_empty() { continue; }
        check_sharing_fact(publication, remote)?;
        stamps.insert(key.clone(), binding_stamp(publication));
    }
    for (index, component) in path.iter().enumerate() {
        let Some(key) = physical_key(component) else { continue; };
        let Some(publication) = facts.get(&key) else { continue; };
        if publication.permission_binding_version != 1 || publication.permission_retired_at.is_some() { continue; }
        let stored = location(publication)?;
        check_sharing_fact(publication, remote)?;
        if stored.entry.path != path[..=index] { return Err(FileError::StaleReference); }
        stamps.insert(key, binding_stamp(publication));
    }
    Ok(stamps)
}
fn check_sharing_fact(publication: &DirectoryPublication, remote: bool) -> Result<(), FileError> {
    if publication.permission_binding_version != 1 || publication.permission_retired_at.is_some()
        || publication.state != "active"
        || (remote && !publication.confirmed()) { return Err(FileError::Unavailable); }
    directory_binding::registered_sequence(publication)?;
    Ok(())
}
fn binding_stamp(publication: &DirectoryPublication) -> DirectoryBindingStamp {
    DirectoryBindingStamp { anchor_id: publication.anchor_id.clone(), publication_epoch: 0,
        location_revision: publication.location_revision, published: false,
        confirmed: true, sharing_revision: 1, permission_binding_version: 1 }
}
pub(super) fn directory_target(root: &RootBinding, publication: &DirectoryPublication) -> Result<LocalFileDirectoryTarget, FileError> {
    Ok(LocalFileDirectoryTarget {
        root_id: root.root_id.clone(), root_security_generation: root.security_generation,
        definition_version: root.definition_version, directory_anchor: publication.permission_anchor(),
        display_name: location(publication)?.display_name,
    })
}
pub(super) fn catalog_contains(roots: &[LocalFileDirectoryCatalogRoot], target: &LocalFileDirectoryTarget) -> bool {
    roots.iter().any(|root| root.root_id == target.root_id
        && root.security_generation == target.root_security_generation
        && root.definition_version == target.definition_version
        && root.directory_anchors.contains(&target.directory_anchor))
}

impl LocalFileManager {
    pub(super) fn root_authorization_target(&self, actor: &TrustedFileActor, root: &RootBinding)
        -> Result<FileAuthorizationTarget, FileError> {
        if actor.is_local_owner() { return Ok(directory_route_target(root, &[], &BTreeMap::new())); }
        if self.permission_observations_incomplete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(FileError::Unavailable);
        }
        let component = authorization_root_component(root);
        if root.continuity.as_ref().and_then(|proof| proof.directories.first())
            .is_none_or(|proof| proof.identity != root.identity || proof.creation_time <= 0) {
            return Err(FileError::Unavailable);
        }
        let key = physical_key(&component).ok_or(FileError::Unavailable)?;
        let mut facts = BTreeMap::new();
        for fact in self.store.directory_permission_facts(&root.root_id, root.security_generation,
            &[key], &[directory_binding::path_key(&[])?])? {
            if fact.state != "active" { return Err(FileError::Unavailable); }
            if !self.permission_current(&fact)? { continue; }
            if facts.insert(fact.physical_key.clone(), fact.clone()).is_some_and(|previous| previous != fact) {
                return Err(FileError::StorageIntegrity);
            }
        }
        let stamps = bindings_for_directory_path(&[], &facts, true)?;
        Ok(directory_route_target(root, &[], &stamps))
    }
    pub(super) fn root_may_serve_shared(&self, root: &RootBinding) -> Result<bool, FileError> {
        Ok(root.source_kind == crate::RootSourceKind::MappedDrive && self.store.directory_permission_projection(None)?
            .iter().any(|row| row.root_id == root.root_id && row.root_generation == root.security_generation))
    }
    pub(super) fn capture_directory_bindings(&self, actor: &TrustedFileActor, entry: &mut BoundEntry) -> Result<(), FileError> {
        if actor.is_local_owner() {
            entry.directory_bindings.clear();
            entry.root_publication = None;
            return Ok(());
        }
        let facts = self.current_permission_facts(actor, &self.root(&entry.root_id)?, &[entry])?;
        entry.directory_bindings = bindings(entry, &facts, true)?;
        Ok(())
    }
    pub(super) fn check_directory_bindings(&self, actor: &TrustedFileActor, entry: &BoundEntry) -> Result<(), FileError> {
        self.recheck_entry_batch(actor, &[entry])
    }
    pub(super) fn recheck_mutation_entry_bindings(&self, actor: &TrustedFileActor, entries: &[&BoundEntry])
        -> RequestAttempt<()> {
        if actor.is_local_owner() { return Ok(()); }
        let Some(first) = entries.first() else { return Ok(()); };
        in_phase(RequestPhase::Qualification, (|| -> Result<(), FileError> {
            if entries.iter().any(|entry| entry.root_id != first.root_id || entry.generation != first.generation) {
                return Err(FileError::StorageIntegrity);
            }
            if entries.iter().any(|entry| entry.root_publication.is_some()
                || entry.directory_bindings.values().any(|stamp| stamp.permission_binding_version != 1)) {
                return Err(FileError::StaleReference);
            }
            Ok(())
        })())?;
        let root = in_phase(RequestPhase::Qualification, self.root(&first.root_id))?;
        let facts = in_phase(RequestPhase::IndependentPermissionMaintenance,
            self.current_permission_facts(actor, &root, entries))?;
        in_phase(RequestPhase::Qualification, (|| -> Result<(), FileError> {
            for entry in entries {
                if bindings(entry, &facts, false)? != entry.directory_bindings { return Err(FileError::StaleReference); }
            }
            Ok(())
        })())
    }
    pub(super) fn capture_mutation_directory_bindings(&self, actor: &TrustedFileActor, entry: &mut BoundEntry)
        -> RequestAttempt<()> {
        if actor.is_local_owner() {
            entry.directory_bindings.clear(); entry.root_publication = None;
            return Ok(());
        }
        let root = in_phase(RequestPhase::Qualification, self.root(&entry.root_id))?;
        let facts = in_phase(RequestPhase::IndependentPermissionMaintenance,
            self.current_permission_facts(actor, &root, &[entry]))?;
        entry.directory_bindings = in_phase(RequestPhase::Qualification, bindings(entry, &facts, true))?;
        Ok(())
    }
    pub(super) fn check_directory_path_bindings(&self, actor: &TrustedFileActor, entry: &BoundEntry) -> Result<(), FileError> {
        if actor.is_local_owner() { return Ok(()); }
        // A file's parent retains its file snapshot; this path is already all directories.
        let mut directory_entry = entry.clone(); directory_entry.snapshot.directory = true;
        let facts = self.current_permission_facts(actor, &self.root(&entry.root_id)?, &[&directory_entry])?;
        if bindings_for_directory_path(&entry.path, &facts, false)? != entry.directory_bindings {
            return Err(FileError::StaleReference);
        }
        Ok(())
    }
    pub(super) fn recheck_entry_batch(&self, actor: &TrustedFileActor, entries: &[&BoundEntry]) -> Result<(), FileError> {
        // The native owner keeps the physical proof, not a remote publication lease.
        if actor.is_local_owner() { return Ok(()); }
        let Some(first) = entries.first() else { return Ok(()); };
        if entries.iter().any(|entry| entry.root_id != first.root_id || entry.generation != first.generation) {
            return Err(FileError::StorageIntegrity);
        }
        if entries.iter().any(|entry| entry.root_publication.is_some()
            || entry.directory_bindings.values().any(|stamp| stamp.permission_binding_version != 1)) {
            return Err(FileError::StaleReference);
        }
        let facts = self.current_permission_facts(actor, &self.root(&first.root_id)?, entries)?;
        for entry in entries {
            if bindings(entry, &facts, false)? != entry.directory_bindings { return Err(FileError::StaleReference); }
        }
        Ok(())
    }
    pub(super) fn bind_child_batch(&self, actor: &TrustedFileActor, children: &mut [(BoundEntry, String)],
        observation: directory_binding::DirectoryPermissionObservation) -> Result<Vec<bool>, FileError> {
        let Some((first, _)) = children.first() else { return Ok(Vec::new()); };
        let entries: Vec<_> = children.iter().map(|(entry, _)| entry).collect();
        let facts = self.observed_permission_facts(actor, &self.root(&first.root_id)?, &entries, observation)?;
        if actor.is_local_owner() {
            for (entry, _) in children.iter_mut() {
                entry.directory_bindings.clear(); entry.root_publication = None;
            }
            return Ok(vec![true; children.len()]);
        }
        children.iter_mut().map(|(entry, _)| match bindings(entry, &facts, true) {
            Ok(stamps) => { entry.directory_bindings = stamps; Ok(true) }
            Err(FileError::Denied | FileError::StaleReference | FileError::Unavailable) => Ok(false),
            Err(error) => Err(error),
        }).collect()
    }
    pub(super) fn publication_projection(&self, actor: &TrustedFileActor, operation: Option<&str>) -> Result<Vec<LocalFileRootAuthorizationProjection>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let owner = actor.task_owner();
        let publications = self.store.directory_permission_projection(operation.map(|operation| (owner.as_str(), operation)))?;
        self.store.roots()?.into_iter().map(|root| {
            let root_anchor = root.shared_anchor();
            let mut directory_anchors = BTreeSet::new();
            for publication in &publications {
                if publication.root_id == root.root_id && publication.root_generation == root.security_generation {
                    if root.source_kind == crate::RootSourceKind::MappedDrive && !self.root_is_quarantined(&root)?
                        && self.permission_current(publication)? { directory_anchors.insert(publication.permission_anchor()); }
                }
            }
            let published = !directory_anchors.is_empty();
            Ok(LocalFileRootAuthorizationProjection { root_id: root.root_id, security_generation: root.security_generation,
                definition_version: root.definition_version, published, root_anchor, directory_anchors })
        }).collect()
    }
    /// Trusted publication callback only: include this original operation's
    /// pending delta, never pending rows from another effect or a root refresh.
    pub fn root_authorization_projection_for_operation(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<Vec<LocalFileRootAuthorizationProjection>, FileError> {
        validate_operation(operation)?;
        self.publication_projection(actor, Some(operation))
    }
    pub fn publish_directory(&self, actor: &TrustedFileActor, request: &LocalFilePublishDirectoryRequest, _now: u64)
        -> Result<LocalFileDirectoryPublicationReceipt, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        // Historical receipts have a read-only lookup below; publication is no
        // longer a permission or a supported mutation in the directory model.
        Err(FileError::Unavailable)
    }
    /// Historical receipt only. No legacy request edits the new catalog.
    pub fn lookup_directory_publication(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<Option<LocalFileDirectoryPublicationReceipt>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        let Some(intent) = self.store.load(&actor.task_owner(), operation)? else { return Ok(None); };
        let original: DirectoryPublication = serde_json::from_value(intent.payload.get("directory_publication").cloned().ok_or(FileError::InvalidRequest)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        original.validate()?;
        let effect = self.lookup_effect(actor, operation)?.ok_or(FileError::StorageIntegrity)?;
        let pending = self.store.directory_publication(&original.anchor_id)?.is_some_and(|current|
            current.pending_catalog_actor.as_deref() == Some(intent.actor_binding.as_str())
                && current.pending_catalog_operation.as_deref() == Some(operation));
        let catalog_state = if effect.state == LocalFileEffectState::Applied && !pending {
            LocalFileDirectoryCatalogState::Retired
        } else { LocalFileDirectoryCatalogState::Pending };
        Ok(Some(LocalFileDirectoryPublicationReceipt { effect, catalog_state, target: None }))
    }
    pub fn published_directory_targets(&self, actor: &TrustedFileActor, request: &LocalFileDirectoryTargetsRequest)
        -> Result<LocalFileDirectoryTargetsPage, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        request.validate().map_err(|_| FileError::InvalidRequest)?;
        let mut result = None;
        self.authorization.fenced_directory_catalog(actor, &mut |catalog| {
            let anchor_ids: Vec<_> = catalog.iter().flat_map(|root| root.directory_anchors.iter())
                .filter_map(|anchor| crate::directory_permission::parse_anchor(anchor).ok().map(|(id, _)| id)).collect();
            let mut after = request.after.clone().unwrap_or_default();
            let mut targets = Vec::new();
            let mut next_after = None;
            let mut scanned = 0;
            loop {
                let rows = self.store.directory_permission_page(&anchor_ids, &after, request.page_size + 1)?;
                if rows.is_empty() { break; }
                let exhausted = rows.len() < usize::from(request.page_size + 1);
                for (key, root, publication) in rows {
                    scanned += 1;
                    let target = match publication {
                        Some(publication) if self.permission_current(&publication)? => directory_target(&root, &publication)?,
                        None => { after = key; continue; },
                        _ => { after = key; continue; },
                    };
                    if catalog_contains(catalog, &target) {
                        if targets.len() == usize::from(request.page_size) { next_after = Some(after.clone()); break; }
                        targets.push(target);
                    }
                    after = key;
                }
                if next_after.is_some() || exhausted { break; }
                if scanned >= SCAN_LIMIT { next_after = Some(after.clone()); break; }
            }
            result = Some(LocalFileDirectoryTargetsPage { targets, next_after });
            Ok(())
        })?;
        result.ok_or(FileError::Unavailable)
    }
    pub fn enter_published_directory(&self, actor: &TrustedFileActor, directory_anchor: &str, now: u64)
        -> Result<LocalFileEntryView, FileError> {
        self.enter_published_directory_scoped(actor, directory_anchor, now, None)
    }
    pub(super) fn enter_published_directory_scoped(&self, actor: &TrustedFileActor, directory_anchor: &str, now: u64,
        scope: Option<&BrowseScope>) -> Result<LocalFileEntryView, FileError> {
        self.check_actor(actor)?;
        let started = std::time::Instant::now();
        let (id, revision) = crate::directory_permission::parse_anchor(directory_anchor)?;
        let publication = self.store.directory_publication(&id)?.ok_or(FileError::Denied)?;
        if !self.permission_current(&publication)? || !publication.confirmed() || publication.location_revision != revision {
            return Err(FileError::Unavailable);
        }
        let mut stored = location(&publication)?;
        // A durable owner-selected location is not a whole-root remote lease.
        stored.entry.root_publication = None;
        let root = self.root(&publication.root_id)?;
        self.check_published(actor, &root)?;
        if root.security_generation != publication.root_generation { return Err(FileError::StaleReference); }
        self.capture_directory_bindings(actor, &mut stored.entry)?;
        let target = self.target(&root, &stored.entry);
        let (allowed, _) = qualify_known_file_action(self.authorization.as_ref(), actor, target,
            ServerFileAction::List, |qualified| {
                let allowed = self.allowed_actions(qualified.snapshot.as_deref(), actor, &qualified.target, Some(qualified.stamp))?;
                let directory = self.open_directory(actor, &root, &stored.entry)?;
                stored.entry.snapshot = directory.snapshot()?.into();
                self.check_directory_bindings(actor, &stored.entry)?;
                Ok((allowed, self.target(&root, &stored.entry)))
            })?;
        self.issue_view_scoped(actor, stored.entry, stored.display_name, allowed, elapsed_now(now, started), scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(name: &str, id: u8) -> BoundComponent {
        BoundComponent { name: name.encode_utf16().collect(),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] },
            creation_time: Some(i64::from(id)) }
    }
    fn entry(path: Vec<BoundComponent>, directory: bool) -> BoundEntry {
        let last = path.last().unwrap();
        BoundEntry { root_id: "root".into(), generation: 1,
            snapshot: StoredSnapshot { identity: last.identity, directory, length: 4,
                creation_time: last.creation_time.unwrap(), last_write_time: 1, change_time: 1,
                attributes: if directory { 0x10 } else { 0x80 } },
            path, directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn facts(path: &[BoundComponent]) -> BTreeMap<String, DirectoryPublication> {
        path.iter().enumerate().map(|(index, component)| {
            let key = physical_key(component).unwrap();
            let publication = DirectoryPublication { anchor_id: format!("{:064x}", index + 1), root_id: "root".into(),
                root_generation: 1, physical_key: key.clone(),
                binding_json: serde_json::to_value(DirectoryIdentity { version: 1, identity: component.identity,
                    creation_time: component.creation_time.unwrap() }).unwrap(),
                directory: true, location_revision: 1,
                location_json: serde_json::to_value(DirectoryLocation { version: 1,
                    entry: entry(path[..=index].to_vec(), true), display_name: format!("directory-{index}"),
                    registered_sequence: Some((index + 1) as u64) }).unwrap(),
                state: "active".into(), published: true, publication_epoch: 1, sharing_stopped: false, sharing_revision: 1,
                pending_catalog_actor: None, pending_catalog_operation: None,
                permission_binding_version: 1,
                permission_path_key: Some(directory_binding::path_key(&path[..=index]).unwrap()), permission_retired_at: None };
            (key, publication)
        }).collect()
    }
    fn root() -> RootBinding {
        let component = component("", 9);
        RootBinding { root_id: "root".into(), label: "Fixture".into(), host_path_utf16: vec![73],
            trusted_source_utf16: vec![73], network: false, identity: component.identity,
            security_generation: 1, definition_version: 1, published: false, shared_display_name: None,
            publication_epoch: 0, pending_publication: None, private_control: None, identity_quarantine: None,
            source_kind: crate::RootSourceKind::MappedDrive,
            continuity: Some(RootContinuityEvidence { version: 1, scheme: component.identity.scheme_name().into(),
                provider: RootWindowsProvider::LocalKernelVolume, filesystem_name_utf16: "NTFS".encode_utf16().collect(),
                volume_serial: 1, volume_observation: None, directories: vec![StoredDirectoryIdentityProof { identity: component.identity, creation_time: 9 }],
                remote_protocol: RootRemoteProtocolObservation::Unavailable { windows_error: 1 }, session_encryption: None }) }
    }
    #[test]
    fn root_preflight_target_matches_real_bound_target_without_constructing_a_snapshot() {
        let root = root();
        let part = component("", 9);
        let mut publication = facts(std::slice::from_ref(&part)).into_values().next().unwrap();
        let mut stored = location(&publication).unwrap();
        stored.entry.path.clear();
        publication.location_json = serde_json::to_value(&stored).unwrap();
        publication.permission_path_key = Some(directory_binding::path_key(&[]).unwrap());
        let facts = [(publication.physical_key.clone(), publication.clone())].into_iter().collect();
        let stamps = bindings_for_directory_path(&[], &facts, true).unwrap();
        let preflight = directory_route_target(&root, &[], &stamps);
        assert_eq!(preflight.directory_anchor, publication.permission_anchor());
        assert!(preflight.ancestor_anchors.is_empty());
        let mut actual = stored.entry;
        actual.snapshot.length = 98_304;
        actual.snapshot.last_write_time += 20;
        actual.snapshot.change_time += 30;
        actual.directory_bindings = stamps;
        assert_eq!(preflight, directory_binding::authorization_target(&root, &actual));
        let physical = directory_route_target(&root, &[], &BTreeMap::new());
        assert_ne!(physical.directory_anchor, preflight.directory_anchor);
        assert_eq!(physical.directory_anchor, component_anchor(&root, &authorization_root_component(&root)));
    }
    #[test]
    fn parent_preflight_targets_the_trusted_parent_route_not_the_selected_child() {
        let root = root();
        let path = vec![component("parent", 1), component("child", 2), component("nested", 3)];
        let facts = facts(&path);
        let mut child = entry(path.clone(), true);
        child.directory_bindings = bindings(&child, &facts, true).unwrap();
        let preflight = parent_authorization_target(&root, &child).unwrap();
        let mut parent = entry(path[..2].to_vec(), true);
        parent.directory_bindings = bindings(&parent, &facts, true).unwrap();
        assert_eq!(preflight, directory_binding::authorization_target(&root, &parent));
        assert_ne!(preflight.directory_anchor, directory_binding::authorization_target(&root, &child).directory_anchor);
        let child_anchor = facts[&physical_key(&path[2]).unwrap()].permission_anchor();
        assert!(!preflight.ancestor_anchors.contains(&child_anchor));
        parent.path.truncate(1);
        let root_target = parent_authorization_target(&root, &parent).unwrap();
        assert_eq!(root_target, directory_route_target(&root, &[], &parent.directory_bindings));
        parent.path.clear();
        assert_eq!(parent_authorization_target(&root, &parent), Err(FileError::Denied));
    }
    #[test]
    fn directory_model_file_action_target_is_exactly_its_parent_not_a_file_acl() {
        let path = vec![component("parent", 1), component("child", 2), component("body.bin", 3)];
        let facts = facts(&path);
        let mut file = entry(path.clone(), false);
        file.directory_bindings = bindings_for_directory_path(&path, &facts, true).unwrap();
        let target = directory_binding::authorization_target(&root(), &file);
        let parent = facts.get(&physical_key(&path[1]).unwrap()).unwrap().permission_anchor();
        let file_leaf = facts.get(&physical_key(&path[2]).unwrap()).unwrap().permission_anchor();
        assert_eq!(target.directory_anchor, parent);
        assert!(!target.ancestor_anchors.contains(&file_leaf));
        assert!(target.ancestor_anchors.contains(&facts.get(&physical_key(&path[0]).unwrap()).unwrap().permission_anchor()));
    }
    #[test]
    fn directory_model_root_loc_applies_without_legacy_publication_or_stop_authority() {
        let root = root();
        let part = component("", 9);
        let mut fact = facts(std::slice::from_ref(&part)).into_values().next().unwrap();
        let mut stored = location(&fact).unwrap();
        stored.entry.path.clear();
        fact.location_json = serde_json::to_value(stored).unwrap();
        fact.permission_path_key = Some(directory_binding::path_key(&[]).unwrap());
        fact.published = false; fact.publication_epoch = 0; fact.sharing_stopped = true;
        let facts = [(fact.physical_key.clone(), fact.clone())].into_iter().collect();
        let mut child = entry(vec![component("child", 1), component("body.bin", 2)], false);
        child.directory_bindings = bindings(&child, &facts, true).unwrap();
        assert!(directory_binding::authorization_target(&root, &child).ancestor_anchors.contains(&fact.permission_anchor()));
        child.path.clear(); child.snapshot.directory = true;
        assert_eq!(directory_binding::authorization_target(&root, &child).directory_anchor, fact.permission_anchor());
    }
    #[test]
    fn directory_model_raw_route_and_entity_proofs_ignore_content_times() {
        let path = vec![component("parent", 1), component("child", 2)];
        let original = facts(&path);
        let mut changed = original.clone();
        for fact in changed.values_mut() {
            let mut stored = location(fact).unwrap();
            stored.entry.snapshot.last_write_time += 10;
            stored.entry.snapshot.change_time += 20;
            fact.location_json = serde_json::to_value(stored).unwrap();
        }
        assert_eq!(bindings_for_directory_path(&path, &changed, true).unwrap(), bindings_for_directory_path(&path, &original, true).unwrap());
        let mut other_entity = path.clone(); other_entity[1].creation_time = Some(200);
        assert_eq!(directory_binding::path_key(&path).unwrap(), directory_binding::path_key(&other_entity).unwrap());
        assert_ne!(physical_key(&path[1]), physical_key(&other_entity[1]));
        let mut other_route = path.clone(); other_route[1].name = "renamed".encode_utf16().collect();
        assert_ne!(directory_binding::path_key(&path).unwrap(), directory_binding::path_key(&other_route).unwrap());
        assert_eq!(bindings_for_directory_path(&other_route, &original, true), Err(FileError::StaleReference));
    }
    fn check_file_parent(path: Vec<BoundComponent>) {
        let facts = facts(&path);
        let mut file_path = path.clone(); file_path.push(component("body.bin", 10));
        let mut file = entry(file_path, false);
        file.directory_bindings = bindings(&file, &facts, true).unwrap();
        assert_eq!(file.directory_bindings.len(), path.len());
        assert_eq!(keys(&[&file]).len(), path.len(), "file ref capture excludes the file leaf");
        let mut parent = file.clone(); parent.path.pop().unwrap();
        assert_eq!(parent.snapshot, file.snapshot, "opening a parent never fabricates a directory snapshot");
        assert_eq!(bindings_for_directory_path(&parent.path, &facts, false).unwrap(), file.directory_bindings);
        if let Some(component) = path.last() {
            let mut changed = facts.clone();
            changed.get_mut(&physical_key(component).unwrap()).unwrap().publication_epoch += 1;
            assert_eq!(bindings_for_directory_path(&parent.path, &changed, false).unwrap(), file.directory_bindings);
            changed.get_mut(&physical_key(component).unwrap()).unwrap().location_revision += 1;
            assert_ne!(bindings_for_directory_path(&parent.path, &changed, false).unwrap(), file.directory_bindings);
            let mut renamed = parent.path.clone(); renamed.last_mut().unwrap().name = "different-location".encode_utf16().collect();
            assert_eq!(bindings_for_directory_path(&renamed, &facts, false), Err(FileError::StaleReference));
        }
    }
    #[test]
    fn file_parent_directory_path_retains_its_leaf_stamp() {
        check_file_parent(vec![component("parent", 1)]);
    }
    #[test]
    fn file_parent_directory_path_retains_deep_ancestor_stamps() {
        check_file_parent(vec![component("parent", 1), component("child", 2), component("nested", 3)]);
    }
    #[test]
    fn file_parent_at_root_has_an_empty_directory_path() {
        check_file_parent(Vec::new());
    }
    #[test]
    fn directory_model_ignores_legacy_stop_but_never_revives_retired_location() {
        let path = vec![component("parent", 1), component("child", 2)];
        let child_key = physical_key(&path[1]).unwrap();
        let mut current = facts(&path);
        let mut old = current.clone();
        let parent_key = physical_key(&path[0]).unwrap();
        old.remove(&parent_key);
        let original = bindings_for_directory_path(&path, &old, true).unwrap();
        assert_eq!(original.len(), 1);
        let stop = current.get_mut(&parent_key).unwrap();
        stop.published = false; stop.publication_epoch = 0; stop.sharing_stopped = true;
        assert!(bindings_for_directory_path(&path, &current, false).is_ok(),
            "legacy Stop is not a second authority for a current loc binding");
        let sibling = vec![component("sibling", 3)];
        assert!(bindings_for_directory_path(&sibling, &current, false).unwrap().is_empty());
        let stop = current.get_mut(&parent_key).unwrap();
        stop.sharing_stopped = false; stop.sharing_revision = 2;
        let current_stamp = bindings_for_directory_path(&path, &current, false).unwrap();
        assert_ne!(current_stamp, original, "a registered ancestor is present independently of its old stop flags");
        current.get_mut(&parent_key).unwrap().permission_retired_at = Some(42);
        assert_eq!(bindings_for_directory_path(&path, &current, false).unwrap(), original,
            "retired location is inert without editing a copied snapshot");

        let mut root = old.remove(&child_key).unwrap();
        let mut location = location(&root).unwrap(); location.entry.path.clear();
        root.permission_path_key = Some(directory_binding::path_key(&[]).unwrap());
        root.location_json = serde_json::to_value(location).unwrap(); root.sharing_stopped = true;
        let root_facts = [(child_key, root)].into_iter().collect();
        assert_eq!(bindings_for_directory_path(&[], &root_facts, false).unwrap().len(), 1);
        assert_eq!(bindings_for_directory_path(&sibling, &root_facts, false).unwrap().len(), 1,
            "a root loc binding applies to descendants independently of old Stop");
    }
}
