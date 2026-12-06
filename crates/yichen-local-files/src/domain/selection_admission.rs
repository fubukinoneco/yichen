use super::*;
use std::path::{Component, Path, Prefix};

// Selection paths come only from the current native picker registry, never a
// member request. A matching path is a candidate, not authority to open it.
fn selected_components(root: &Path, selected: &Path) -> Option<Vec<OsString>> {
    let mut base = root.components();
    let mut choice = selected.components();
    loop {
        let Some(component) = base.next() else { break };
        let current = choice.next()?;
        let same = match (component, current) {
            (Component::Prefix(a), Component::Prefix(b)) => match (a.kind(), b.kind()) {
                (Prefix::Disk(a) | Prefix::VerbatimDisk(a), Prefix::Disk(b) | Prefix::VerbatimDisk(b)) =>
                    a.eq_ignore_ascii_case(&b),
                _ => a.as_os_str() == b.as_os_str(),
            },
            (Component::RootDir, Component::RootDir) => true,
            (Component::Normal(a), Component::Normal(b)) => a == b,
            _ => false,
        };
        if !same { return None; }
    }
    if !root.is_absolute() || !selected.is_absolute() { return None; }
    choice.map(|component| match component {
        Component::Normal(name) => Some(name.to_owned()),
        _ => None,
    }).collect()
}

pub(super) fn selected_preparation_matches(
    plan: &download_preparation::PreparationPlan, selected: &Path, name: &str,
    source: &DownloadPreparationSource,
) -> Result<(), FileError> {
    if plan.source != *source || plan.name != name { return Err(FileError::Conflict); }
    let matches = match &plan.destination {
        SinkDestination::BoundRoot(bound) => {
            let root = PathBuf::from(OsString::from_wide(&bound.root.host_path_utf16));
            selected_components(&root, selected).is_some_and(|components| {
                components.len() == bound.parent.path.len()
                    && components.iter().zip(&bound.parent.path)
                        .all(|(name, proof)| name.encode_wide().eq(proof.name.iter().copied()))
            })
        }
        SinkDestination::NativeOwnerSelectedDestination(destination) => {
            let original = PathBuf::from(OsString::from_wide(&destination.parent.path_utf16));
            selected_source::SelectedRoute::from_directory_path(selected)?
                == selected_source::SelectedRoute::from_directory_path(&original)?
        }
    };
    if matches { Ok(()) } else { Err(FileError::Conflict) }
}

impl LocalFileManager {
    /// Repeated native selection must name the original passive preparation.
    /// Bound tasks check the current parent, never reopen an old target or stage;
    /// validation creates no slot, intent or filesystem effect.
    pub fn validate_selected_download_preparation(
        &self, native_owner: &TrustedFileActor, operation_id: &str, selected_directory: &Path,
        name: &str, source: &DownloadPreparationSource,
    ) -> Result<(), FileError> {
        self.validate_selected_download_preparation_choice(native_owner, operation_id, selected_directory,
            name, source, false)
    }

    pub fn validate_selected_existing_download_preparation(
        &self, native_owner: &TrustedFileActor, operation_id: &str, selected_file: &Path,
        source: &DownloadPreparationSource,
    ) -> Result<(), FileError> {
        let (parent, name) = selected_overwrite::selected_existing_path(selected_file)?;
        self.validate_selected_download_preparation_choice(native_owner, operation_id, &parent,
            &name, source, true)
    }

    fn validate_selected_download_preparation_choice(
        &self, native_owner: &TrustedFileActor, operation_id: &str, selected_directory: &Path,
        name: &str, source: &DownloadPreparationSource, overwrite: bool,
    ) -> Result<(), FileError> {
        self.check_actor(native_owner)?;
        if !native_owner.is_local_owner() { return Err(FileError::Denied); }
        source.check_owner(native_owner)?;
        validate_operation(operation_id)?;
        validate_new_name(name)?;
        let record = self.store.download_preparation(&native_owner.task_owner(), operation_id)?;
        let (plan, binding) = download_preparation::decode(&record)?;
        if binding.as_ref().is_some_and(|binding| binding.operation_id != operation_id
            || binding.owner_binding != native_owner.task_owner()) {
            return Err(FileError::StorageIntegrity);
        }
        selected_preparation_matches(&plan, selected_directory, name, source)?;
        selected_overwrite::validate_download_destination(&plan.destination, name)?;
        let planned_overwrite = match &plan.destination {
            SinkDestination::BoundRoot(bound) => bound.target.is_some(),
            SinkDestination::NativeOwnerSelectedDestination(selected) => selected.target.is_some(),
        };
        if planned_overwrite != overwrite { return Err(FileError::Conflict); }
        let reopen_target = overwrite && record.state == crate::DownloadPreparationState::Prepared;
        if overwrite && !matches!(record.state, crate::DownloadPreparationState::Prepared | crate::DownloadPreparationState::Bound) {
            return Err(if record.state == crate::DownloadPreparationState::Retired { FileError::Conflict } else { FileError::EffectUncertain });
        }
        // A Bound replay queries the original operation, including its receipt
        // or unknown outcome. That is not authority to reopen its old target.
        if reopen_target { self.check_selected_overwrite_reopen_state(native_owner, operation_id)?; }
        match &plan.destination {
            SinkDestination::BoundRoot(bound) => {
                let root = self.root(&bound.root.root_id)?;
                if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
                    return Err(FileError::StaleReference);
                }
                self.check_published(native_owner, &root)?;
                let parent = self.open_directory(native_owner, &root, &bound.parent)?;
                Self::assert_public_name(&self.private_exclusions()?, parent.snapshot()?.into(),
                    &name.encode_utf16().collect::<Vec<_>>())?;
                if !overwrite || reopen_target {
                    let target = bound.target.as_ref().unwrap_or(&bound.parent);
                    self.authorization.authorize(native_owner, &self.target(&root, target),
                        if overwrite { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile })?;
                    if reopen_target { self.open_file(native_owner, &root, target, false)?; }
                }
            }
            SinkDestination::NativeOwnerSelectedDestination(destination) => {
                if destination.slot.actor_binding != native_owner.task_owner() { return Err(FileError::Denied); }
                self.validate_selected_destination_parent(native_owner, selected_directory, &destination.parent, name)?;
                if reopen_target {
                    let held = self.open_selected_destination_for_retirement(native_owner, destination)?;
                    self.check_selected_overwrite_target(native_owner, destination, &held)?;
                }
            }
        }
        self.check_actor(native_owner)
    }

    /// Native-owner-only admission from a currently qualified picker selection.
    /// The caller retains its person/component/profile/epoch selection checks.
    /// This does not enroll a new root, publish a path, or borrow an owner's ref.
    pub fn admit_selected_file_source(
        self: &Arc<Self>,
        native_owner: &TrustedFileActor,
        selected_path: &Path,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSource, FileError> {
        let started = std::time::Instant::now();
        let view = self.admit_selected_entry(native_owner, selected_path, false, now, started)?;
        self.transfer_source(native_owner, &view.entry_ref, &view.revision, limits,
            elapsed_now(now, started))
    }

    /// Creation only. An arbitrary unmatched SaveAs folder is not silently
    /// enrolled or substituted; the current root and private-control are needed.
    pub fn prepare_selected_download_receiver(
        self: &Arc<Self>,
        native_owner: &TrustedFileActor,
        selected_directory: &Path,
        name: &str,
        operation_id: &str,
        total_bytes: u64,
        limits: FileTransferLimits,
        now: u64,
    ) -> Result<LocalFileTransferSink, FileError> {
        let started = std::time::Instant::now();
        validate_operation(operation_id)?;
        validate_new_name(name)?;
        let view = self.admit_selected_entry(native_owner, selected_directory, true, now, started)?;
        self.prepare_download_receiver(native_owner, &view.entry_ref, name, None,
            operation_id, total_bytes, limits, elapsed_now(now, started))
    }

    /// Durable passive receiver preparation before any canonical Enqueue. Only
    /// the later Host descriptor can supply the source's binding generation.
    pub fn prepare_selected_download_receiver_durable(
        self: &Arc<Self>, native_owner: &TrustedFileActor, selected_directory: &Path,
        name: &str, operation_id: &str, source: &DownloadPreparationSource,
        limits: FileTransferLimits, now: u64,
    ) -> Result<LocalFileTransferSink, FileError> {
        let started = std::time::Instant::now();
        self.check_actor(native_owner)?;
        if !native_owner.is_local_owner() { return Err(FileError::Denied); }
        source.check_owner(native_owner)?;
        if limits.max_chunk_bytes == 0 || source.total_bytes.div_ceil(u64::from(limits.max_chunk_bytes))
            > LOCAL_FILE_STAGING_CHUNK_LIMIT { return Err(FileError::LimitExceeded); }
        validate_operation(operation_id)?;
        validate_new_name(name)?;
        if self.selected_root_binding(selected_directory)?.is_none() {
            return self.prepare_unbound_selected_receiver(native_owner, selected_directory, name,
                operation_id, source, limits, now);
        }
        let view = self.admit_selected_entry(native_owner, selected_directory, true, now, started)?;
        self.prepare_sink(native_owner, &view.entry_ref, name, None, operation_id,
            source.total_bytes, limits, elapsed_now(now, started), Some(source.clone()), None)
    }

    /// Explicit existing-file choice from the current native picker registry.
    /// A retry reopens the original paired entity proof, never the current name.
    pub fn prepare_selected_existing_download_receiver_durable(
        self: &Arc<Self>, native_owner: &TrustedFileActor, selected_file: &Path,
        operation_id: &str, source: &DownloadPreparationSource,
        limits: FileTransferLimits, now: u64,
    ) -> Result<LocalFileTransferSink, FileError> {
        let started = std::time::Instant::now();
        self.qualify_selected_source_owner(native_owner)?;
        source.check_owner(native_owner)?;
        validate_operation(operation_id)?;
        let (parent, name) = selected_overwrite::selected_existing_path(selected_file)?;
        if limits.max_chunk_bytes == 0 || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES
            || source.total_bytes > limits.max_object_bytes
            || source.total_bytes.div_ceil(u64::from(limits.max_chunk_bytes)) > LOCAL_FILE_STAGING_CHUNK_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        match self.store.download_preparation(&native_owner.task_owner(), operation_id) {
            Ok(_) => {
                self.check_selected_overwrite_reopen_state(native_owner, operation_id)?;
                self.validate_selected_existing_download_preparation(native_owner, operation_id, selected_file, source)?;
                return self.reopen_download_preparation(native_owner, operation_id, source);
            }
            Err(FileError::NotFound) => {}
            Err(error) => return Err(error),
        }
        if self.selected_root_binding(&parent)?.is_none() {
            return self.prepare_unbound_selected_receiver_choice(native_owner, &parent, &name, true,
                operation_id, source, limits, elapsed_now(now, started));
        }
        let target = self.admit_selected_entry(native_owner, selected_file, false, now, started)?;
        let directory = self.admit_selected_entry(native_owner, &parent, true, now, started)?;
        self.prepare_sink(native_owner, &directory.entry_ref, &name,
            Some((&target.entry_ref, &target.revision)), operation_id, source.total_bytes,
            limits, elapsed_now(now, started), Some(source.clone()), None)
    }

    fn admit_selected_entry(
        &self,
        actor: &TrustedFileActor,
        selected: &Path,
        directory: bool,
        now: u64,
        started: std::time::Instant,
    ) -> Result<LocalFileEntryView, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let (root, components) = self.selected_root_binding(selected)?.ok_or(FileError::Unavailable)?;
        let entry = self.open_selected_bound_entry(actor, &root, components, directory)?;
        let label = entry.path.last().map_or_else(|| root.label.clone(), |component|
            display_name(&OsString::from_wide(&component.name)));
        self.entry_view(actor, &root, entry, label, elapsed_now(now, started))
    }

    pub(super) fn selected_root_binding(&self, selected: &Path)
        -> Result<Option<(RootBinding, Vec<OsString>)>, FileError> {
        let mut candidates = self.store.roots()?.into_iter().filter_map(|root| {
            let path = PathBuf::from(OsString::from_wide(&root.host_path_utf16));
            selected_components(&path, selected).map(|components| (root, components))
        });
        let Some(candidate) = candidates.next() else { return Ok(None); };
        if candidates.next().is_some() { return Err(FileError::Unavailable); }
        Ok(Some(candidate))
    }

    pub(super) fn open_selected_bound_entry(&self, actor: &TrustedFileActor, root: &RootBinding,
        components: Vec<OsString>, directory: bool) -> Result<BoundEntry, FileError> {
        if !directory && components.is_empty() { return Err(FileError::Denied); }
        let exclusions = self.private_exclusions()?;
        let mut parent = self.open_root(&root)?;
        let mut path = Vec::with_capacity(components.len());
        let mut snapshot: StoredSnapshot = parent.snapshot()?.into();
        for (index, name) in components.iter().enumerate() {
            let wide: Vec<u16> = name.encode_wide().collect();
            Self::assert_public_name(&exclusions, parent.snapshot()?.into(), &wide)?;
            if directory || index + 1 < components.len() {
                parent = parent.open_directory(name)?;
                snapshot = parent.snapshot()?.into();
            } else {
                snapshot = parent.open_file(name, false)?.snapshot()?.into();
            }
            Self::assert_public_entity(&exclusions, &snapshot)?;
            path.push(BoundComponent { name: wide, identity: snapshot.identity,
                creation_time: (snapshot.creation_time > 0).then_some(snapshot.creation_time) });
        }
        if snapshot.directory != directory { return Err(FileError::Denied); }
        let current = self.root(&root.root_id)?;
        if &current != root { return Err(FileError::StaleReference); }
        self.check_actor(actor)?;
        let mut entry = BoundEntry { root_id: root.root_id.clone(), generation: root.security_generation,
            path, snapshot, directory_bindings: BTreeMap::new(), root_publication: None };
        self.capture_directory_bindings(actor, &mut entry)?;
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections_match_only_bound_components_not_display_names_or_other_roots() {
        let root = Path::new(r"I:\synthetic\root");
        assert_eq!(selected_components(root, Path::new(r"\\?\i:\synthetic\root\child\file.bin")),
            Some(vec![OsString::from("child"), OsString::from("file.bin")]));
        assert_eq!(selected_components(root, root), Some(Vec::new()));
        for rejected in [r"I:\synthetic\root-other\file.bin", r"I:\synthetic\Root\file.bin",
            r"I:\synthetic\root\..\other", r"J:\synthetic\root\file.bin", r"relative\file.bin"] {
            assert_eq!(selected_components(root, Path::new(rejected)), None);
        }
    }
}
