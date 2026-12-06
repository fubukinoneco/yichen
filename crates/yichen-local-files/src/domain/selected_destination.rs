use super::*;
use crate::{private_control::StoredSelectedParent, selected_destination_storage::{PrivateSlotReference, StoredPrivateSlot}};
use selected_source::{RoutePrefix, SelectedRoute};
use std::path::Path;
use yichen_file_native::ObjectSnapshot;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SelectedDestination {
    pub parent: StoredSelectedParent,
    pub slot: PrivateSlotReference,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<selected_overwrite::SelectedOverwriteTarget>,
}
impl SelectedDestination {
    pub(super) fn validate(&self) -> Result<(), FileError> {
        self.parent.validate()?;
        validate_operation(&self.slot.operation_id)?;
        if self.slot.actor_binding.len() != 64 || !self.slot.actor_binding.bytes().all(|v| v.is_ascii_hexdigit()) {
            return Err(FileError::StorageIntegrity);
        }
        SelectedRoute::from_directory_path(Path::new(&OsString::from_wide(&self.parent.path_utf16)))
            .map_err(|_| FileError::StorageIntegrity)?;
        if let Some(target) = &self.target { target.validate(&self.parent)?; }
        Ok(())
    }
}

pub struct SelectedSlotPreparation {
    pub operation_id: String,
    pub state: String,
    pub receipt: Option<LocalFileEffectReceipt>,
}

pub(super) struct HeldSelectedDestination {
    pub parent: NativeDirectory,
    _base: NativeDirectory,
    selected_ancestors: Vec<NativeDirectory>,
    slot_ancestors: Vec<NativeDirectory>,
    slot_proof: StoredSelectedParent,
    pub private: NativePrivateDirectory,
    pub(super) reservation: PrivateControlReservation,
    target: Option<selected_overwrite::SelectedOverwriteTarget>,
}

fn parent_path(proof: &StoredSelectedParent) -> PathBuf {
    PathBuf::from(OsString::from_wide(&proof.path_utf16))
}
fn entity(snapshot: ObjectSnapshot) -> StoredDirectoryIdentityProof {
    StoredDirectoryIdentityProof { identity: snapshot.identity.into(), creation_time: snapshot.creation_time }
}

impl LocalFileManager {
    pub(super) fn validate_selected_destination_parent(&self, owner: &TrustedFileActor,
        path: &Path, expected: &StoredSelectedParent, name: &str) -> Result<(), FileError> {
        let (_, parent, _, _) = self.open_selected_destination_parent(owner, path, Some(expected))?;
        Self::assert_public_name(&self.private_exclusions()?, parent.snapshot()?.into(),
            &name.encode_utf16().collect::<Vec<_>>())
    }

    pub(super) fn open_selected_destination_for_retirement(&self, owner: &TrustedFileActor,
        destination: &SelectedDestination) -> Result<HeldSelectedDestination, FileError> {
        let (base, parent, ancestors, _) = self.open_selected_destination_parent(owner,
            &parent_path(&destination.parent), Some(&destination.parent))?;
        self.open_selected_slot(owner, base, parent, ancestors, destination)
    }

    fn selected_parent_walk(&self, base: &NativeDirectory, path: &Path, expected: Option<&StoredSelectedParent>)
        -> Result<(NativeDirectory, Vec<NativeDirectory>), FileError> {
        crate::read_diagnostics::selected_destination_walk();
        let route = SelectedRoute::from_directory_path(path)?;
        let exclusions = self.private_exclusions()?;
        let mut current = base.clone();
        let mut held = vec![base.clone()];
        Self::assert_public_entity(&exclusions, &current.snapshot()?.into())?;
        for name in &route.components {
            Self::assert_public_name(&exclusions, current.snapshot()?.into(), name)?;
            current = current.open_directory(&OsString::from_wide(name))?;
            Self::assert_public_entity(&exclusions, &current.snapshot()?.into())?;
            held.push(current.clone());
        }
        if let Some(expected) = expected {
            if entity(current.snapshot()?) != expected.entity
                || continuity_contradiction(&expected.continuity, &root_continuity(&current)?)?.is_some() {
                return Err(FileError::StaleReference);
            }
        }
        Ok((current, held))
    }

    fn open_selected_destination_parent(&self, owner: &TrustedFileActor, path: &Path,
        expected: Option<&StoredSelectedParent>)
        -> Result<(NativeDirectory, NativeDirectory, Vec<NativeDirectory>, StoredSelectedParent), FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        let route = SelectedRoute::from_directory_path(path)?;
        let RoutePrefix::Drive { letter } = route.prefix else { return Err(FileError::Unavailable); };
        let drive = yichen_file_native::LogicalDrive::new(letter)?;
        let connected = self.native.resolve_drive(drive, None)?;
        let source: Vec<u16> = connected.source.encode_wide().collect();
        if expected.is_some_and(|proof| proof.trusted_source_utf16 != source) {
            return Err(FileError::StaleReference);
        }
        let base = self.native.open_connected(&connected, expected.map(|proof| proof.entity.identity.scheme()), None)?;
        let (parent, ancestors) = self.selected_parent_walk(&base, path, expected)?;
        let proof = StoredSelectedParent { path_utf16: path.as_os_str().encode_wide().collect(),
            trusted_source_utf16: source, continuity: root_continuity(&parent)?, entity: entity(parent.snapshot()?) };
        proof.validate()?;
        let current = self.native.resolve_drive(drive, None)?;
        if current.network != connected.network || current.source != connected.source { return Err(FileError::StaleReference); }
        self.recheck_selected_source_owner(owner, &qualification)?;
        Ok((base, parent, ancestors, proof))
    }

    fn slot_parent_proof(&self, slot: &StoredPrivateSlot, selected: &StoredSelectedParent)
        -> Result<StoredSelectedParent, FileError> {
        if slot.state != "bound" { return Err(FileError::EffectUncertain); }
        let proof = match &slot.binding.location {
            PrivateControlLocation::BoundRoot { root_id, root_generation } => {
                let root = self.root(root_id)?;
                let private = root.private_control.as_ref().ok_or(FileError::StaleReference)?;
                qualify_writable_root(&root)?;
                if self.root_is_quarantined(&root)? || root.security_generation < *root_generation
                    || root.identity != slot.binding.parent.identity
                    || root.continuity.as_ref().and_then(|proof| proof.directories.first()) != Some(&slot.binding.parent)
                    || private.name_utf16 != slot.binding.name_utf16
                    || slot.binding.created.is_none_or(|created| created.identity != private.identity) {
                    return Err(FileError::StaleReference);
                }
                StoredSelectedParent { path_utf16: root.host_path_utf16,
                    trusted_source_utf16: root.trusted_source_utf16,
                    continuity: root.continuity.ok_or(FileError::Unavailable)?, entity: slot.binding.parent }
            }
            PrivateControlLocation::NativeOwnerSelectedParent(proof) => proof.clone(),
        };
        proof.validate()?;
        if proof.continuity.provider != selected.continuity.provider {
            return Err(FileError::Unavailable);
        }
        let selected_route = SelectedRoute::from_directory_path(&parent_path(selected))?;
        let slot_route = SelectedRoute::from_directory_path(&parent_path(&proof))?;
        if selected_route.prefix != slot_route.prefix || proof.trusted_source_utf16 != selected.trusted_source_utf16
            || proof.entity.identity.volume() != selected.entity.identity.volume()
            || proof.entity.identity.scheme() != selected.entity.identity.scheme()
            || slot.binding.created.is_none_or(|created| created.creation_time <= 0
                || created.identity.volume() != selected.entity.identity.volume()
                || created.identity.scheme() != selected.entity.identity.scheme()) {
            return Err(FileError::Unavailable);
        }
        Ok(proof)
    }

    fn open_selected_slot(&self, owner: &TrustedFileActor, base: NativeDirectory, parent: NativeDirectory,
        selected_ancestors: Vec<NativeDirectory>, destination: &SelectedDestination)
        -> Result<HeldSelectedDestination, FileError> {
        destination.validate()?;
        if destination.slot.actor_binding != owner.task_owner() { return Err(FileError::Denied); }
        let slot = self.store.selected_private_slot(&destination.slot)?;
        let slot_proof = self.slot_parent_proof(&slot, &destination.parent)?;
        let (slot_parent, slot_ancestors) = self.selected_parent_walk(&base, &parent_path(&slot_proof), Some(&slot_proof))?;
        let created = slot.binding.created.ok_or(FileError::EffectUncertain)?;
        let private = slot_parent.open_private_directory(&OsString::from_wide(&slot.binding.name_utf16), created.identity.into())?;
        if entity(private.snapshot()?) != created { return Err(FileError::StaleReference); }
        let held = HeldSelectedDestination { _base: base, parent, selected_ancestors, slot_ancestors,
            slot_proof, private, reservation: slot.binding, target: destination.target.clone() };
        self.check_selected_destination_held(owner, destination, &held, None)?;
        Ok(held)
    }

    pub(super) fn check_selected_destination_held(&self, owner: &TrustedFileActor, destination: &SelectedDestination,
        held: &HeldSelectedDestination, name: Option<&str>) -> Result<(), FileError> {
        let qualification = self.qualify_selected_source_owner(owner)?;
        destination.validate()?;
        if destination.target != held.target { return Err(FileError::StorageIntegrity); }
        if destination.slot.actor_binding != owner.task_owner() { return Err(FileError::Denied); }
        let current = self.store.selected_private_slot(&destination.slot)?;
        if current.state != "bound" || current.binding != held.reservation
            || self.slot_parent_proof(&current, &destination.parent)? != held.slot_proof { return Err(FileError::StaleReference); }
        let exclusions = self.private_exclusions()?;
        for (proof, ancestors) in [(&destination.parent, &held.selected_ancestors), (&held.slot_proof, &held.slot_ancestors)] {
            let route = SelectedRoute::from_directory_path(&parent_path(proof))?;
            self.check_selected_mapping(&route,
                matches!(proof.continuity.provider, RootWindowsProvider::WindowsLanmanRedirector { .. }),
                &proof.trusted_source_utf16)?;
            if ancestors.len() != proof.continuity.directories.len() || ancestors.len() != route.components.len() + 1 {
                return Err(FileError::StorageIntegrity);
            }
            for (index, (directory, expected)) in ancestors.iter().zip(proof.continuity.directories.iter().rev()).enumerate() {
                let snapshot = directory.snapshot()?;
                if entity(snapshot) != *expected { return Err(FileError::StaleReference); }
                Self::assert_public_entity(&exclusions, &snapshot.into())?;
                if let Some(next) = route.components.get(index) { Self::assert_public_name(&exclusions, snapshot.into(), next)?; }
            }
        }
        if entity(held.parent.snapshot()?) != destination.parent.entity
            || Some(entity(held.private.snapshot()?)) != held.reservation.created { return Err(FileError::StaleReference); }
        if let Some(name) = name {
            let wide: Vec<u16> = name.encode_utf16().collect();
            if destination.target.as_ref().is_some_and(|target| target.name_utf16 != wide) {
                return Err(FileError::StorageIntegrity);
            }
            Self::assert_public_name(&exclusions, held.parent.snapshot()?.into(), &wide)?;
        }
        self.check_selected_mapping(&SelectedRoute::from_directory_path(&parent_path(&destination.parent))?,
            matches!(destination.parent.continuity.provider, RootWindowsProvider::WindowsLanmanRedirector { .. }),
            &destination.parent.trusted_source_utf16)?;
        self.recheck_selected_source_owner(owner, &qualification)
    }

    pub(super) fn selected_slot_preparation(&self, owner: &TrustedFileActor, destination: &SelectedDestination)
        -> Result<SelectedSlotPreparation, FileError> {
        self.qualify_selected_source_owner(owner)?;
        if destination.slot.actor_binding != owner.task_owner() { return Err(FileError::Denied); }
        let slot = self.store.selected_private_slot(&destination.slot)?;
        let effect = self.store.load(&destination.slot.actor_binding, &destination.slot.operation_id)?
            .ok_or(FileError::StorageIntegrity)?;
        Ok(SelectedSlotPreparation { operation_id: destination.slot.operation_id.clone(), state: slot.state, receipt: effect.receipt })
    }

    fn create_selected_slot(&self, owner: &TrustedFileActor, parent: &NativeDirectory,
        intent: &StoredIntent, reserved: &PrivateControlReservation) -> Result<(), FileError> {
        self.with_ordered_file_effect(owner, intent, |admitted| self.authorization.fenced_effect(owner, &[], &mut || {
            self.qualify_selected_source_owner(owner)?;
            if entity(parent.snapshot()?) != reserved.parent { return Err(FileError::StaleReference); }
            let previous = self.store.load(&intent.actor_binding, &intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
            if previous.state != LocalFileEffectState::Prepared || previous.receipt.is_some() { return Err(FileError::EffectUncertain); }
            self.store.start_effect(admitted, &serde_json::to_value(reserved).map_err(|_| FileError::StorageIntegrity)?)?;
            let name = String::from_utf16(&reserved.name_utf16).map_err(|_| FileError::StorageIntegrity)?;
            let private = match parent.create_private_directory(&name) {
                Ok(private) => private,
                Err(error) => {
                    if let Some(refused) = native_refusal(error) {
                        self.store.refuse_private_control(admitted)?;
                        self.store.reject_native_refusal(admitted, refused)?;
                        return Err(refused);
                    }
                    return Err(FileError::EffectUncertain);
                }
            };
            let mut created = reserved.clone();
            created.created = Some(entity(private.snapshot().map_err(|_| FileError::EffectUncertain)?));
            self.store.private_control_created(admitted, reserved, &created)?;
            self.store.with_effect_transaction(|tx| {
                PostgresLocalFileStore::bind_private_control_reservation(tx, admitted, &created)?;
                let receipt = LocalFileEffectReceipt { operation_id: admitted.operation_id.clone(),
                    state: LocalFileEffectState::Applied, accepted_sequence: admitted.accepted_sequence,
                    failure: None, entry: None, recycle_id: None };
                PostgresLocalFileStore::finish(tx, admitted, &receipt, &serde_json::json!({"selected_private_slot":created}))?;
                Ok(receipt)
            })
        }))?;
        Ok(())
    }

    pub(super) fn prepare_unbound_selected_receiver(self: &Arc<Self>, owner: &TrustedFileActor, path: &Path,
        name: &str, operation: &str, source: &DownloadPreparationSource, limits: FileTransferLimits, now: u64)
        -> Result<LocalFileTransferSink, FileError> {
        self.prepare_unbound_selected_receiver_choice(owner, path, name, false, operation, source, limits, now)
    }

    pub(super) fn prepare_unbound_selected_receiver_choice(self: &Arc<Self>, owner: &TrustedFileActor, path: &Path,
        name: &str, overwrite: bool, operation: &str, source: &DownloadPreparationSource,
        limits: FileTransferLimits, now: u64) -> Result<LocalFileTransferSink, FileError> {
        let started = std::time::Instant::now();
        source.check_owner(owner)?;
        validate_operation(operation)?;
        validate_new_name(name)?;
        if limits.max_chunk_bytes == 0 || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES
            || source.total_bytes > limits.max_object_bytes
            || source.total_bytes.div_ceil(u64::from(limits.max_chunk_bytes)) > LOCAL_FILE_STAGING_CHUNK_LIMIT {
            return Err(FileError::LimitExceeded);
        }
        self.qualify_selected_source_owner(owner)?;
        match self.store.download_preparation(&owner.task_owner(), operation) {
            Ok(record) => {
                let (plan, _) = download_preparation::decode(&record)?;
                if plan.source != *source || plan.name != name || plan.destination.selected().is_none_or(|selected|
                    parent_path(&selected.parent) != path || selected.target.is_some() != overwrite) { return Err(FileError::Conflict); }
                return self.reopen_download_preparation(owner, operation, source);
            }
            Err(FileError::NotFound) => {}
            Err(error) => return Err(error),
        }
        let (base, parent, ancestors, proof) = self.open_selected_destination_parent(owner, path, None)?;
        Self::assert_public_name(&self.private_exclusions()?, parent.snapshot()?.into(), &name.encode_utf16().collect::<Vec<_>>())?;
        let target = if overwrite {
            Some(self.capture_selected_overwrite_target(owner, &parent, &proof, name, limits)?)
        } else {
            match parent.open_file(OsStr::new(name), false) {
                Ok(_) => return Err(FileError::Conflict),
                Err(yichen_file_native::NativeError::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
            None
        };
        let mut selected = None;
        if let Some(slot) = self.store.selected_parent_slot(&owner.task_owner(), proof.entity)? {
            if slot.state != "bound" { return Err(FileError::EffectUncertain); }
            selected = Some(slot.reference);
        }
        if selected.is_none() {
            for slot in self.store.selected_private_candidates(&owner.task_owner(), proof.entity.identity)? {
                let destination = SelectedDestination { parent: proof.clone(), slot: slot.reference.clone(), target: target.clone() };
                match self.open_selected_slot(owner, base.clone(), parent.clone(), ancestors.clone(), &destination) {
                    Ok(_) => { selected = Some(slot.reference); break; }
                    Err(FileError::StaleReference | FileError::Unavailable | FileError::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let (slot, create) = match selected {
            Some(slot) => (slot, None),
            None => {
                // Never create an extra automatic slot at the base drive root.
                if SelectedRoute::from_directory_path(path)?.components.is_empty() { return Err(FileError::Unavailable); }
                let slot = PrivateSlotReference { actor_binding: owner.task_owner(), operation_id: token()? };
                let reservation = PrivateControlReservation { location: PrivateControlLocation::NativeOwnerSelectedParent(proof.clone()),
                    parent: proof.entity, name_utf16: new_private_directory_name()?.encode_utf16().collect(), created: None };
                let payload = serde_json::json!({"selected_private_slot":reservation,"original_preparation":operation});
                let intent = StoredIntent { actor_binding: slot.actor_binding.clone(), operation_id: slot.operation_id.clone(),
                    request_digest: hex(&Sha256::digest(serde_json::to_vec(&payload).map_err(|_| FileError::StorageIntegrity)?)),
                    payload, state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None };
                (slot, Some((intent, reservation)))
            }
        };
        let destination = SelectedDestination { parent: proof, slot, target };
        let id = token()?;
        let stage_name = format!("stage-{id}");
        let plan = download_preparation::PreparationPlan { source: source.clone(),
            destination: SinkDestination::NativeOwnerSelectedDestination(destination.clone()),
            name: name.into(), stage_name: stage_name.clone(), max_chunk_bytes: limits.max_chunk_bytes };
        self.store.reserve_selected_receiver_preparation(&id, &owner.task_owner(), operation,
            &serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?, elapsed_now(now, started),
            &destination.slot, create.as_ref().map(|(intent, reservation)| (intent, reservation)))?;
        if let Some((intent, reservation)) = &create { self.create_selected_slot(owner, &parent, intent, reservation)?; }
        let held = self.open_selected_slot(owner, base, parent, ancestors, &destination)?;
        if destination.target.is_some() { self.check_selected_overwrite_target(owner, &destination, &held)?; }
        let created = (|| {
            let file = held.private.create_staging(&stage_name)?;
            file.sync()?;
            let snapshot = file.snapshot()?;
            if snapshot.length != 0 || snapshot.directory || snapshot.creation_time <= 0 { return Err(FileError::StorageIntegrity); }
            Ok((file, snapshot))
        })();
        let (file, snapshot) = match created {
            Ok(value) => value,
            Err(_) => { self.store.uncertain_download_preparation(&id, &owner.task_owner()); return Err(FileError::EffectUncertain); }
        };
        let binding = StagingBinding { owner_binding: owner.task_owner(),
            destination: SinkDestination::NativeOwnerSelectedDestination(destination), name: name.into(), stage_name,
            stage_identity: snapshot.identity.into(), stage_creation_time: Some(snapshot.creation_time),
            sink_object: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: id.clone(),
                version: object_revision(held.target.as_ref().map_or(held.parent.snapshot()?.into(), |target| target.snapshot)), binding_generation: 1 },
            operation_id: operation.into(), total_bytes: source.total_bytes, max_chunk_bytes: limits.max_chunk_bytes,
            preparation_source: Some(source.clone()), upload_preparation: None, download_receiver: None };
        self.check_selected_destination_held(owner, binding.destination.selected().ok_or(FileError::StorageIntegrity)?, &held, Some(name))?;
        self.store.complete_download_preparation(&id, &owner.task_owner(), &binding, elapsed_now(now, started))?;
        Ok(LocalFileTransferSink { manager: self.clone(), actor: owner.clone(), staging_id: id,
            binding, descriptor: None, download_source: None, receiving_download: true,
            published_entry: None, file, selected_destination: Some(held) })
    }

    pub(super) fn reopen_selected_receiver(self: &Arc<Self>, owner: &TrustedFileActor, stage: &str,
        binding: StagingBinding, source: Option<DownloadSourceAuthority>) -> Result<LocalFileTransferSink, FileError> {
        self.qualify_selected_source_owner(owner)?;
        let destination = binding.destination.selected().ok_or(FileError::Denied)?;
        if binding.owner_binding != owner.task_owner() || binding.upload_preparation.is_some()
            || binding.preparation_source.is_none() || binding.stage_creation_time.is_none_or(|birth| birth <= 0)
            || binding.sink_object.binding_generation != 1 { return Err(FileError::StorageIntegrity); }
        if destination.target.is_some() { self.check_selected_overwrite_reopen_state(owner, &binding.operation_id)?; }
        self.store.require_live_receiver(stage, &owner.task_owner())?;
        let (base, parent, ancestors, _) = self.open_selected_destination_parent(owner, &parent_path(&destination.parent), Some(&destination.parent))?;
        let held = self.open_selected_slot(owner, base, parent, ancestors, destination)?;
        if destination.target.is_some() { self.check_selected_overwrite_target(owner, destination, &held)?; }
        let file = held.private.open_staging(OsStr::new(&binding.stage_name))?;
        check_staging_entity(&binding, file.snapshot()?.into())?;
        let descriptor = if source.is_some() {
            Some(serde_json::from_value(self.store.load_staging::<StagingBinding>(stage, &owner.task_owner())?.0)
                .map_err(|_| FileError::StorageIntegrity)?)
        } else {
            if file.snapshot()?.length != 0 { return Err(FileError::EffectUncertain); }
            None
        };
        self.check_selected_destination_held(owner, destination, &held, Some(&binding.name))?;
        self.store.require_live_receiver(stage, &owner.task_owner())?;
        Ok(LocalFileTransferSink { manager: self.clone(), actor: owner.clone(), staging_id: stage.into(),
            binding, descriptor, download_source: source, receiving_download: true,
            published_entry: None, file, selected_destination: Some(held) })
    }
}
