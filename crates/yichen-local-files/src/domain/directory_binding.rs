use super::*;
use crate::directory_publication::DirectoryPublication;
use publications::{DirectoryIdentity, DirectoryLocation, location, physical_key};
use super::directory_observation_index::DirectoryObservationIndex;
use std::cell::Cell;

thread_local! { static FILE_TURN: Cell<usize> = const { Cell::new(0) }; }
struct FileTurnScope(usize);
impl Drop for FileTurnScope {
    fn drop(&mut self) { FILE_TURN.with(|active| active.set(self.0)); }
}

#[cfg(test)]
#[path = "directory_binding_pending_tests.rs"]
mod pending_tests;

#[cfg(test)]
mod tests {
    use super::*;
    fn component(name: &str, id: u8) -> BoundComponent {
        BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
    }
    fn entry(path: Vec<BoundComponent>) -> BoundEntry {
        let leaf = path.last().unwrap();
        BoundEntry { root_id: "root".into(), generation: 1,
            snapshot: StoredSnapshot { identity: leaf.identity, directory: true, length: 0,
                creation_time: leaf.creation_time.unwrap(), last_write_time: 1, change_time: 1, attributes: 0x10 },
            path, directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn fact(path: Vec<BoundComponent>, sequence: Option<u64>, revision: u64) -> DirectoryPublication {
        let entry = entry(path); let leaf = entry.path.last().unwrap();
        DirectoryPublication { anchor_id: format!("{:064x}", leaf.creation_time.unwrap()), root_id: "root".into(), root_generation: 1,
            physical_key: physical_key(leaf).unwrap(), directory: true,
            binding_json: serde_json::to_value(DirectoryIdentity { version: 1, identity: leaf.identity, creation_time: leaf.creation_time.unwrap() }).unwrap(),
            location_revision: revision, permission_path_key: Some(path_key(&entry.path).unwrap()),
            location_json: serde_json::to_value(DirectoryLocation { version: 1, entry, display_name: "Directory".into(), registered_sequence: sequence }).unwrap(),
            state: "active".into(), published: false, publication_epoch: 0, sharing_stopped: false, sharing_revision: 1,
            pending_catalog_actor: None, pending_catalog_operation: None, permission_binding_version: 1, permission_retired_at: None }
    }
    fn stored_proof(actor: &str, state: LocalFileEffectState) -> StoredIntent {
        let proof = DirectoryPermissionInvalidation { expected: fact(vec![component("A", 1)], Some(7), 1), through_sequence: 10 };
        let (payload, digest) = proof_payload(&proof).unwrap();
        let operation_id = format!("binding-retire.{digest}");
        let accepted_sequence = if matches!(state, LocalFileEffectState::Prepared | LocalFileEffectState::Rejected) { None } else { Some(11) };
        let receipt = if matches!(state, LocalFileEffectState::Prepared | LocalFileEffectState::EffectStarted | LocalFileEffectState::BackupMoved) {
            None
        } else { Some(LocalFileEffectReceipt { operation_id: operation_id.clone(), state, accepted_sequence,
            failure: if state == LocalFileEffectState::Rejected { Some(LocalFileEffectFailure::StaleReference) } else { None },
            entry: None, recycle_id: None }) };
        StoredIntent { actor_binding: actor.into(), operation_id, request_digest: digest, payload, state, receipt, accepted_sequence }
    }
    #[test]
    fn held_route_is_not_a_fresh_observation_of_a_new_deny_location() {
        let held = entry(vec![component("A", 1)]);
        let current = fact(vec![component("B", 1)], Some(12), 2);
        assert!(!contradicts_observation(&current, &component("", 9), &[&held], None).unwrap());
        assert_eq!(publications::bindings(&held, &[(current.physical_key.clone(), current)].into_iter().collect(), false),
            Err(FileError::StaleReference), "the old ref fails without retiring the new binding");
    }
    #[test]
    fn delayed_native_observation_cannot_retire_a_registration_completed_after_it_started() {
        let observed = entry(vec![component("A", 1)]);
        let current = fact(vec![component("B", 1)], Some(12), 2);
        assert!(!contradicts_observation(&current, &component("", 9), &[&observed],
            Some(DirectoryPermissionObservation { through_sequence: 11 })).unwrap());
        assert!(contradicts_observation(&current, &component("", 9), &[&observed],
            Some(DirectoryPermissionObservation { through_sequence: 12 })).unwrap(),
            "only a new positive native proof after that registration can prove a subsequent change");
    }
    #[test]
    fn retirement_proof_mask_cannot_cover_new_location_or_new_descendant_deny() {
        let path = vec![component("A", 1)];
        let proof = DirectoryPermissionInvalidation { expected: fact(path.clone(), Some(7), 1), through_sequence: 10 };
        assert!(proof.covers(&fact(path.clone(), Some(7), 1)).unwrap());
        assert!(!proof.covers(&fact(path.clone(), Some(11), 2)).unwrap());
        let child = vec![component("A", 1), component("child", 2)];
        assert!(proof.covers(&fact(child.clone(), Some(9), 1)).unwrap());
        assert!(!proof.covers(&fact(child.clone(), Some(11), 1)).unwrap());
        assert!(!proof.covers(&fact(child, None, 1)).unwrap(), "missing sequence is unknown, not proof of a change");
    }
    #[test]
    fn old_location_json_without_fifo_sequence_is_not_current_remote_qualification() {
        let old = fact(vec![component("A", 1)], None, 1);
        assert!(location(&old).is_ok(), "historical original receipt remains readable");
        assert_eq!(registered_sequence(&old), Err(FileError::Unavailable));
        assert!(!DirectoryPermissionObservation { through_sequence: 50 }.covers(&old).unwrap());
        assert!(matches!(registered_binding(&old, None), Err(FileError::StorageIntegrity)));
        let registered = registered_binding(&old, Some(51)).unwrap();
        assert_eq!(registered_sequence(&registered), Ok(51));
        assert_eq!(registered_sequence(&old), Err(FileError::Unavailable), "pre-admission intent is not rewritten");
    }
    #[test]
    fn durable_directory_proof_keeps_all_actor_original_state_operation_and_receipt() {
        for actor in ["original-owner", "original-member"] {
            for state in [LocalFileEffectState::Prepared, LocalFileEffectState::EffectStarted, LocalFileEffectState::BackupMoved,
                LocalFileEffectState::Rejected, LocalFileEffectState::ReconcileRequired, LocalFileEffectState::Applied] {
                let original = stored_proof(actor, state);
                let bytes = serde_json::to_vec(&original).unwrap();
                let recovered: StoredIntent = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(serde_json::to_value(&recovered).unwrap(), serde_json::to_value(&original).unwrap());
                let proof = validate_proof_intent(&recovered).unwrap();
                assert!(proof.covers(&proof.expected).unwrap(), "Rejected/Applied still mask a covered current loc after restart");
                let mask = StoredDirectoryPermissionInvalidation { proof, intent: recovered };
                assert_eq!(mask.intent.actor_binding, actor);
                assert_eq!(mask.intent.operation_id, original.operation_id);
                assert_eq!(mask.intent.receipt, original.receipt);
                assert_eq!(mask.intent.accepted_sequence, original.accepted_sequence);
            }
        }
    }
    #[test]
    fn durable_directory_proof_is_immutable_and_rejects_mismatched_original_receipt() {
        let original = stored_proof("original-owner", LocalFileEffectState::Applied);
        let mut widened = original.clone();
        widened.payload["directory_binding_retirement"]["through_sequence"] = serde_json::json!(12);
        assert_eq!(validate_proof_intent(&widened), Err(FileError::StorageIntegrity));
        let mut changed = original.clone();
        changed.receipt.as_mut().unwrap().operation_id = "other-original-op".into();
        assert_eq!(validate_proof_intent(&changed), Err(FileError::StorageIntegrity));
        changed = original.clone(); changed.receipt.as_mut().unwrap().accepted_sequence = Some(12);
        assert_eq!(validate_proof_intent(&changed), Err(FileError::StorageIntegrity));
        changed = original.clone(); changed.receipt = None;
        assert_eq!(validate_proof_intent(&changed), Err(FileError::StorageIntegrity));
        let mut unknown = stored_proof("original-owner", LocalFileEffectState::ReconcileRequired);
        unknown.payload["directory_binding_retirement"]["expected"]["location_json"].as_object_mut().unwrap().remove("registered_sequence");
        assert_eq!(validate_proof_intent(&unknown), Err(FileError::StorageIntegrity));
    }
    #[test]
    fn only_definitively_rejected_directory_proof_can_retry_without_changing_original_owner() {
        let original = stored_proof("original-owner", LocalFileEffectState::Rejected);
        let before = serde_json::to_value(&original).unwrap();
        let retry = rejected_proof_retry(&original).unwrap();
        assert_eq!(retry.actor_binding, original.actor_binding);
        assert_ne!(retry.operation_id, original.operation_id);
        assert_eq!(retry.payload, original.payload); assert_eq!(retry.request_digest, original.request_digest);
        assert_eq!(retry.state, LocalFileEffectState::Prepared);
        assert!(retry.receipt.is_none() && retry.accepted_sequence.is_none());
        assert_eq!(serde_json::to_value(&retry).unwrap(), serde_json::to_value(rejected_proof_retry(&original).unwrap()).unwrap());
        assert_eq!(serde_json::to_value(&original).unwrap(), before, "the original rejected receipt is not rewritten");
        for state in [LocalFileEffectState::Prepared, LocalFileEffectState::EffectStarted, LocalFileEffectState::BackupMoved,
            LocalFileEffectState::ReconcileRequired, LocalFileEffectState::Applied] {
            assert!(matches!(rejected_proof_retry(&stored_proof("original-owner", state)), Err(FileError::EffectUncertain)));
        }
    }
    #[test]
    fn reregistered_parent_does_not_cancel_proof_of_its_old_child_or_cover_new_child_deny() {
        let proof = validate_proof_intent(&stored_proof("original-owner", LocalFileEffectState::Applied)).unwrap();
        let new_parent = fact(vec![component("A", 1)], Some(11), 2);
        assert!(!crate::directory_permission::permission_location_matches(&new_parent, &proof.expected));
        assert!(!proof.covers(&new_parent).unwrap());
        let old_child = fact(vec![component("A", 1), component("child", 2)], Some(9), 1);
        assert!(proof.covers(&old_child).unwrap(), "descendant qualification is independent of parent CAS");
        let new_child = fact(vec![component("A", 1), component("child", 2)], Some(12), 2);
        assert!(!proof.covers(&new_child).unwrap());
        let replacement_ancestor = fact(vec![component("A", 3), component("child", 2)], Some(9), 1);
        assert!(!proof.covers(&replacement_ancestor).unwrap(), "same text path is not the same BoundComponent proof");
        let restored = validate_proof_intent(&stored_proof("original-owner", LocalFileEffectState::Applied)).unwrap();
        assert_eq!(restored, proof); assert!(restored.covers(&old_child).unwrap());
    }
    #[test]
    fn owner_physical_output_never_calls_unavailable_shared_qualification_with_existing_fact() {
        let current = fact(vec![component("A", 1)], Some(7), 1);
        let facts: BTreeMap<_, _> = [(current.physical_key.clone(), current)].into_iter().collect();
        let calls = Cell::new(0);
        let mut incomplete = |_: &DirectoryPublication| {
            calls.set(calls.get() + 1);
            Err(FileError::Unavailable)
        };
        assert!(retain_shared_permission_facts(true, facts.clone(), &mut incomplete).unwrap().is_empty());
        assert_eq!(calls.get(), 0, "owner physical output does not consume shared current qualification");
        assert_eq!(retain_shared_permission_facts(false, facts, &mut incomplete), Err(FileError::Unavailable));
        assert_eq!(calls.get(), 1, "remote output keeps the fail-closed contract");
    }
    #[test]
    fn unknown_birth_or_unknown_ancestor_is_not_directory_change_proof() {
        let root = component("", 9);
        let path = vec![component("A", 1)];
        let mut actual = entry(path.clone()).snapshot;
        assert!(!has_known_directory_change(&root, &path, actual));
        for birth in [0, -1] {
            actual.creation_time = birth;
            assert!(!has_known_directory_change(&root, &path, actual), "unknown current birth is not positive change proof");
        }
        actual.creation_time = 2;
        assert!(has_known_directory_change(&root, &path, actual), "a known birth change still qualifies");
        actual.creation_time = 1; actual.identity = component("A", 2).identity;
        assert!(has_known_directory_change(&root, &path, actual), "a known entity replacement still qualifies");
        for birth in [None, Some(0), Some(-1)] {
            let unknown = BoundComponent { creation_time: birth, ..path[0].clone() };
            assert!(!has_known_directory_change(&root, &[unknown.clone()], actual));
            assert!(!has_known_directory_change(&root, &[unknown, path[0].clone()], actual),
                "a known leaf below unknown ancestry cannot retire any old descendant binding");
        }
        let unknown_root = BoundComponent { creation_time: None, ..root.clone() };
        assert!(!has_known_directory_change(&unknown_root, &[], actual));
    }
}

#[derive(Clone, Copy)]
pub(super) struct DirectoryPermissionObservation {
    pub(super) through_sequence: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DirectoryPermissionInvalidation {
    expected: DirectoryPublication,
    through_sequence: u64,
}
#[derive(Clone)]
pub(super) struct StoredDirectoryPermissionInvalidation {
    proof: DirectoryPermissionInvalidation,
    intent: StoredIntent,
}
fn proof_payload(proof: &DirectoryPermissionInvalidation) -> Result<(serde_json::Value, String), FileError> {
    let payload = serde_json::json!({"directory_binding_retirement":proof});
    let digest = hex(&Sha256::digest(serde_json::to_vec(&payload).map_err(|_| FileError::StorageIntegrity)?));
    Ok((payload, digest))
}
fn validate_proof_intent(intent: &StoredIntent) -> Result<DirectoryPermissionInvalidation, FileError> {
    let proof: DirectoryPermissionInvalidation = serde_json::from_value(intent.payload.get("directory_binding_retirement")
        .cloned().ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?;
    proof.expected.validate()?;
    if proof.expected.permission_binding_version != 1 || !proof.expected.directory
        || proof.through_sequence == 0 || proof.through_sequence > i64::MAX as u64
        || !(DirectoryPermissionObservation { through_sequence: proof.through_sequence }).covers(&proof.expected)? {
        return Err(FileError::StorageIntegrity);
    }
    let (payload, digest) = proof_payload(&proof)?;
    if intent.actor_binding.is_empty() || intent.payload != payload || intent.request_digest != digest
        || intent.operation_id.strip_prefix("binding-retire.").is_none_or(|id| id.len() != 64
            || !id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
        || intent.accepted_sequence.is_some_and(|sequence| sequence <= proof.through_sequence || sequence > i64::MAX as u64) {
        return Err(FileError::StorageIntegrity);
    }
    validate_operation(&intent.operation_id)?;
    if let Some(receipt) = &intent.receipt {
        if receipt.operation_id != intent.operation_id || receipt.state != intent.state
            || receipt.accepted_sequence != intent.accepted_sequence || receipt.entry.is_some() || receipt.recycle_id.is_some()
            || (receipt.state == LocalFileEffectState::Rejected) != receipt.failure.is_some() {
            return Err(FileError::StorageIntegrity);
        }
    }
    match intent.state {
        LocalFileEffectState::Prepared if intent.receipt.is_none() => {},
        LocalFileEffectState::EffectStarted | LocalFileEffectState::BackupMoved
            if intent.accepted_sequence.is_some() && intent.receipt.is_none() => {},
        LocalFileEffectState::Rejected if intent.receipt.is_some() => {},
        LocalFileEffectState::Applied | LocalFileEffectState::ReconcileRequired
            if intent.accepted_sequence.is_some() && intent.receipt.is_some() => {},
        _ => return Err(FileError::StorageIntegrity),
    }
    Ok(proof)
}
fn rejected_proof_retry(original: &StoredIntent) -> Result<StoredIntent, FileError> {
    validate_proof_intent(original)?;
    if original.state != LocalFileEffectState::Rejected { return Err(FileError::EffectUncertain); }
    let receipt = original.receipt.as_ref().ok_or(FileError::StorageIntegrity)?;
    let operation_id = format!("binding-retire.{}", hex(&Sha256::digest(serde_json::to_vec(
        &(&original.operation_id, receipt)).map_err(|_| FileError::StorageIntegrity)?)));
    Ok(StoredIntent { actor_binding: original.actor_binding.clone(), operation_id,
        request_digest: original.request_digest.clone(), payload: original.payload.clone(),
        state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None })
}
pub(super) fn recover_permission_invalidations(store: &PostgresLocalFileStore)
    -> Result<BTreeMap<(String, String), StoredDirectoryPermissionInvalidation>, FileError> {
    let mut proofs = BTreeMap::new();
    let mut after = (String::new(), String::new());
    loop {
        let page = store.directory_permission_proof_page((&after.0, &after.1), 256)?;
        if page.is_empty() { break; }
        for intent in page {
            let proof = validate_proof_intent(&intent)?;
            let key = (intent.actor_binding.clone(), intent.operation_id.clone());
            if key <= after { return Err(FileError::StorageIntegrity); }
            after = key.clone();
            if proofs.len() == SCAN_LIMIT { return Err(FileError::LimitExceeded); }
            proofs.insert(key, StoredDirectoryPermissionInvalidation { proof, intent });
        }
    }
    Ok(proofs)
}
impl DirectoryPermissionObservation {
    fn covers(self, value: &DirectoryPublication) -> Result<bool, FileError> {
        Ok(location(value)?.registered_sequence.is_some_and(|sequence| sequence <= self.through_sequence))
    }
}
impl DirectoryPermissionInvalidation {
    fn covers(&self, value: &DirectoryPublication) -> Result<bool, FileError> {
        if self.expected.root_id != value.root_id || self.expected.root_generation != value.root_generation {
            return Ok(false);
        }
        if self.expected.anchor_id == value.anchor_id
            && !crate::directory_permission::permission_location_matches(value, &self.expected) { return Ok(false); }
        Ok(DirectoryPermissionObservation { through_sequence: self.through_sequence }.covers(value)?
            && location(value)?.entry.path.starts_with(&location(&self.expected)?.entry.path))
    }
}
pub(super) fn registered_sequence(value: &DirectoryPublication) -> Result<u64, FileError> {
    location(value)?.registered_sequence.ok_or(FileError::Unavailable)
}
#[cfg(test)]
fn contradicts_observation(fact: &DirectoryPublication, root_part: &BoundComponent, entries: &[&BoundEntry],
    observation: Option<DirectoryPermissionObservation>) -> Result<bool, FileError> {
    if observation.is_none() { return Ok(false); }
    DirectoryObservationIndex::new(&fact.root_id, fact.root_generation, root_part, entries)?.contradicts(fact, observation)
}
fn retain_shared_permission_facts(local_owner: bool, facts: BTreeMap<String, DirectoryPublication>,
    mut qualify: impl FnMut(&DirectoryPublication) -> Result<bool, FileError>)
    -> Result<BTreeMap<String, DirectoryPublication>, FileError> {
    if local_owner { return Ok(BTreeMap::new()); }
    let mut retained = BTreeMap::new();
    for (key, fact) in facts {
        if qualify(&fact)? { retained.insert(key, fact); }
    }
    Ok(retained)
}

pub(super) fn path_key(path: &[BoundComponent]) -> Result<String, FileError> {
    let names: Vec<_> = path.iter().map(|part| &part.name).collect();
    Ok(hex(&Sha256::digest(serde_json::to_vec(&names).map_err(|_| FileError::StorageIntegrity)?)))
}
fn root_component(root: &RootBinding) -> Result<BoundComponent, FileError> {
    let birth = root.continuity.as_ref().and_then(|proof| proof.directories.first())
        .filter(|proof| proof.identity == root.identity && proof.creation_time > 0)
        .map(|proof| proof.creation_time).ok_or(FileError::Unavailable)?;
    Ok(BoundComponent { name: Vec::new(), identity: root.identity, creation_time: Some(birth) })
}
fn has_known_directory_change(root_part: &BoundComponent, old_path: &[BoundComponent], actual: StoredSnapshot) -> bool {
    let component = old_path.last().unwrap_or(root_part);
    actual.creation_time > 0 && component.creation_time.is_some_and(|birth| birth > 0)
        && old_path.iter().all(|part| part.creation_time.is_some_and(|birth| birth > 0))
        && (component.identity != actual.identity || component.creation_time != Some(actual.creation_time))
}
pub(super) fn authorization_target(root: &RootBinding, entry: &BoundEntry) -> FileAuthorizationTarget {
    let path = &entry.path[..entry.path.len().saturating_sub(usize::from(!entry.snapshot.directory))];
    let root_anchor = publications::root_bound_anchor(root, entry);
    let mut ancestors: BTreeSet<_> = std::iter::once(root_anchor.clone())
        .chain(path.iter().map(|part| publications::bound_anchor(root, entry, part))).collect();
    let directory_anchor = path.last().map_or(root_anchor, |part| publications::bound_anchor(root, entry, part));
    ancestors.remove(&directory_anchor);
    FileAuthorizationTarget { root_id: root.root_id.clone(), root_security_generation: root.security_generation,
        definition_version: root.definition_version, directory_anchor, ancestor_anchors: ancestors }
}
fn now() -> u64 {
    u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_millis()).unwrap_or(i64::MAX as u64).min(i64::MAX as u64)
}
pub(super) fn registered_binding(original: &DirectoryPublication, sequence: Option<u64>) -> Result<DirectoryPublication, FileError> {
    let sequence = sequence.filter(|value| *value > 0 && *value <= i64::MAX as u64)
        .ok_or(FileError::StorageIntegrity)?;
    let mut stored = location(original)?;
    if stored.registered_sequence.is_some_and(|previous| previous != sequence) { return Err(FileError::StorageIntegrity); }
    stored.registered_sequence = Some(sequence);
    let mut registered = original.clone();
    registered.location_json = serde_json::to_value(stored).map_err(|_| FileError::StorageIntegrity)?;
    Ok(registered)
}

impl LocalFileManager {
    pub(super) fn start_directory_permission_observation(&self, root: &RootBinding)
        -> Result<DirectoryPermissionObservation, FileError> {
        // Capture before the first native route proof, not after child stat.
        // This reads local state once and never waits for an unfinished turn.
        Ok(DirectoryPermissionObservation { through_sequence: if root.source_kind == crate::RootSourceKind::MappedDrive {
            self.store.completed_effect_sequence()?
        } else { 0 } })
    }
    pub(super) fn with_permission_observation_fence<T>(&self,
        effect: impl FnOnce() -> Result<T, FileError>) -> Result<T, FileError> {
        let previous = FILE_TURN.with(|active| active.replace(self as *const Self as usize));
        let _scope = FileTurnScope(previous);
        effect()
    }

    pub(super) fn finish_permission_observations(&self, actor: &TrustedFileActor) {
        let _ = self.flush_permission_invalidations(actor);
    }
    /// The tail runs only after the original callback has released its A1 S/X
    /// and file transaction. It never re-enters FIFO from a native effect.
    pub(super) fn with_ordered_file_effect(&self, actor: &TrustedFileActor, intent: &StoredIntent,
        effect: impl FnOnce(&StoredIntent) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        let result = self.store.with_ordered_effect(intent, |admitted| {
            self.with_permission_observation_fence(|| effect(admitted))
        });
        // A failed retirement retains its proof mask and original metadata op;
        // it cannot make the original native outcome replayable or valid again.
        let _ = self.flush_permission_invalidations(actor);
        result
    }

    pub(super) fn permission_current(&self, value: &DirectoryPublication) -> Result<bool, FileError> {
        if self.permission_observations_incomplete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(FileError::Unavailable);
        }
        if !value.permission_current() { return Ok(false); }
        registered_sequence(value)?;
        for invalid in self.permission_invalidations.lock().map_err(|_| FileError::Unavailable)?.values() {
            if invalid.proof.covers(value)? { return Ok(false); }
        }
        Ok(true)
    }

    pub(super) fn record_permission_invalidation(&self, actor: &TrustedFileActor, value: &DirectoryPublication,
        observation: DirectoryPermissionObservation) -> Result<(), FileError> {
        if !observation.covers(value)? { return Ok(()); }
        let proof = DirectoryPermissionInvalidation { expected: value.clone(), through_sequence: observation.through_sequence };
        let (payload, digest) = proof_payload(&proof)?;
        let original = StoredIntent { actor_binding: actor.task_owner(), operation_id: format!("binding-retire.{digest}"),
            request_digest: digest, payload, state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None };
        let key = (original.actor_binding.clone(), original.operation_id.clone());
        // Install the conservative mask even if the local prepare ACK is lost.
        // A successful observation is acknowledged only after durable prepare.
        {
            let mut invalid = self.permission_invalidations.lock().map_err(|_| FileError::Unavailable)?;
            if invalid.len() < SCAN_LIMIT || invalid.contains_key(&key) {
                invalid.insert(key.clone(), StoredDirectoryPermissionInvalidation { proof: proof.clone(), intent: original.clone() });
            } else {
                self.permission_observations_incomplete.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let stored = match self.store.prepare(&original) {
            Ok(stored) => stored,
            Err(error) => {
                self.permission_observations_incomplete.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(error);
            }
        };
        if validate_proof_intent(&stored)? != proof { return Err(FileError::StorageIntegrity); }
        if let Some(mask) = self.permission_invalidations.lock().map_err(|_| FileError::Unavailable)?.get_mut(&key) {
            mask.intent = stored;
        }
        // The proof is durable even when the bounded mask was exhausted.
        // Sharing remains unavailable, but that limit is not a physical-read error.
        Ok(())
    }

    pub(super) fn observe_directory_mismatch(&self, actor: &TrustedFileActor, root: &RootBinding,
        old_path: &[BoundComponent], actual: StoredSnapshot, observation: DirectoryPermissionObservation) -> Result<(), FileError> {
        if root.source_kind != crate::RootSourceKind::MappedDrive { return Ok(()); }
        if !has_known_directory_change(&root_component(root)?, old_path, actual) {
            return Ok(());
        }
        let prefix = serde_json::to_value(old_path).map_err(|_| FileError::StorageIntegrity)?;
        let facts = self.store.directory_permission_dependents(&root.root_id, root.security_generation, &prefix,
            observation.through_sequence)?;
        for fact in facts {
            if location(&fact)?.entry.path.starts_with(old_path) { self.record_permission_invalidation(actor, &fact, observation)?; }
        }
        if !actor.is_local_owner() && !FILE_TURN.with(|active| active.get() == self as *const Self as usize) {
            self.flush_permission_invalidations(actor)?;
        }
        Ok(())
    }

    pub(super) fn current_permission_facts(&self, actor: &TrustedFileActor, root: &RootBinding,
        entries: &[&BoundEntry]) -> Result<BTreeMap<String, DirectoryPublication>, FileError> {
        if actor.is_local_owner() { return Ok(BTreeMap::new()); }
        // Held refs contain an old route, not a new native observation. A
        // mismatching current loc must stay intact and make that ref stale.
        self.permission_facts(actor, root, entries, None)
    }
    pub(super) fn observed_permission_facts(&self, actor: &TrustedFileActor, root: &RootBinding,
        entries: &[&BoundEntry], observation: DirectoryPermissionObservation)
        -> Result<BTreeMap<String, DirectoryPublication>, FileError> {
        self.permission_facts(actor, root, entries, Some(observation))
    }
    fn permission_facts(&self, actor: &TrustedFileActor, root: &RootBinding,
        entries: &[&BoundEntry], observation: Option<DirectoryPermissionObservation>)
        -> Result<BTreeMap<String, DirectoryPublication>, FileError> {
        if root.source_kind != crate::RootSourceKind::MappedDrive { return Ok(BTreeMap::new()); }
        // A lost local proof ACK or exhausted bounded mask is not permission to
        // return a remote current binding. Activation recovers durable facts;
        // personal physical reads remain independent of shared maintenance.
        if !actor.is_local_owner() && self.permission_observations_incomplete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(FileError::Unavailable);
        }
        let root_part = root_component(root)?;
        let observed = if actor.is_local_owner() {
            DirectoryObservationIndex::for_owner_observation(&root.root_id, root.security_generation, &root_part, entries)?
        } else { DirectoryObservationIndex::new(&root.root_id, root.security_generation, &root_part, entries)? };
        let physical = observed.physical_keys();
        let paths = observed.path_keys();
        let mut facts = BTreeMap::new();
        // Bound each query, retaining the request's exact routes. This is not a
        // directory-content cache, filesystem search or ancestor List grant.
        let chunks = physical.len().max(paths.len()).div_ceil(512);
        for chunk in 0..chunks {
            let start = chunk * 512;
            let p = &physical[start.min(physical.len())..(start + 512).min(physical.len())];
            let q = &paths[start.min(paths.len())..(start + 512).min(paths.len())];
            for fact in self.store.directory_permission_facts(&root.root_id, root.security_generation, p, q)? {
                if fact.state != "active" {
                    if actor.is_local_owner() { continue; }
                    return Err(FileError::Unavailable);
                }
                if observed.contradicts(&fact, observation)? {
                    self.record_permission_invalidation(actor, &fact, observation.ok_or(FileError::StorageIntegrity)?)?;
                }
                if let Some(previous) = facts.insert(fact.physical_key.clone(), fact.clone()) {
                    if previous != fact { return Err(FileError::StorageIntegrity); }
                }
            }
        }
        // Fresh owner observations have already completed their local prepare
        // above; personal output is not a shared-current qualification result.
        // Local store/proof errors are not swallowed by this output boundary.
        let retained = retain_shared_permission_facts(actor.is_local_owner(), facts, |fact| self.permission_current(fact))?;
        // Filter against the proof mask before a successful flush removes it;
        // never return the pre-retirement row as if its loc were still current.
        // Personal reads do not connect to or wait for shared A1 maintenance.
        if !actor.is_local_owner() && !FILE_TURN.with(|active| active.get() == self as *const Self as usize) {
            self.flush_permission_invalidations(actor)?;
        }
        Ok(retained)
    }

    fn flush_permission_invalidations(&self, actor: &TrustedFileActor) -> Result<(), FileError> {
        if FILE_TURN.with(|active| active.get() == self as *const Self as usize) { return Ok(()); }
        let invalid: Vec<_> = self.permission_invalidations.lock().map_err(|_| FileError::Unavailable)?
            .values().cloned().collect();
        for invalid in invalid {
            let proof = &invalid.proof;
            let retired_at = now();
            let (payload, digest) = proof_payload(proof)?;
            let original_key = (invalid.intent.actor_binding.clone(), invalid.intent.operation_id.clone());
            let mut original = match self.store.load(&original_key.0, &original_key.1)? {
                Some(intent) => intent,
                None if invalid.intent.state == LocalFileEffectState::Prepared
                    && invalid.intent.accepted_sequence.is_none() && invalid.intent.receipt.is_none() => self.store.prepare(&invalid.intent)?,
                None => return Err(FileError::StorageIntegrity),
            };
            let mut intent = None;
            // Definitive rejection is not an unknown effect. A later qualified
            // attempt has its own original ID; rejected receipts stay immutable.
            for _ in 0..16 {
                if validate_proof_intent(&original)? != *proof { return Err(FileError::StorageIntegrity); }
                if original.state != LocalFileEffectState::Rejected {
                    intent = Some(original);
                    break;
                }
                // The current actor acquires the fence, not ownership of this
                // original metadata operation or its uncertain receipt.
                original = self.store.prepare(&rejected_proof_retry(&original)?)?;
            }
            let intent = intent.ok_or(FileError::Unavailable)?;
            let mut projected = false;
            let result = if intent.state == LocalFileEffectState::Prepared {
                self.store.with_ordered_effect(&intent, |admitted| {
                    let receipt = self.authorization.fenced_directory_binding_reconciliation(actor, &mut || {
                        self.retire_permission_metadata(admitted, proof, retired_at, true)
                    })?;
                    projected = true;
                    Ok(receipt)
                })
            } else { Err(FileError::EffectUncertain) };
            if projected { result?; } else {
                // Restore only this metadata operation's catalog completion.
                // No native effect, FIFO intake or new grant is replayed here.
                let current = self.store.load(&intent.actor_binding, &intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
                if !matches!(current.state, LocalFileEffectState::Applied | LocalFileEffectState::ReconcileRequired) {
                    return Err(result.err().unwrap_or(FileError::EffectUncertain));
                }
                self.authorization.fenced_directory_binding_reconciliation(actor, &mut || {
                    let original = self.store.load(&intent.actor_binding, &intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
                    if original.state != current.state || original.receipt != current.receipt
                        || original.accepted_sequence != current.accepted_sequence
                        || original.payload != payload || original.request_digest != digest {
                        return Err(FileError::Conflict);
                    }
                    if original.state == LocalFileEffectState::Applied {
                        // A restored proof may still cover an old descendant
                        // after the parent has been registered again. Reapply
                        // only its original metadata CAS, keeping the receipt.
                        return self.retire_permission_metadata(&original, proof, retired_at, false);
                    }
                    self.retire_permission_metadata(&original, proof, retired_at, false)
                })?;
            }
            let mut pending = self.permission_invalidations.lock().map_err(|_| FileError::Unavailable)?;
            if pending.get(&original_key).is_some_and(|current| current.proof == *proof) { pending.remove(&original_key); }
        }
        Ok(())
    }

    fn retire_permission_metadata(&self, intent: &StoredIntent, proof: &DirectoryPermissionInvalidation,
        retired_at: u64, start: bool) -> Result<LocalFileEffectReceipt, FileError> {
        let expected = &proof.expected;
        self.store.with_effect_transaction(|tx| {
            crate::storage::catalog_lock(tx)?;
            root_lock(tx, &expected.root_id)?;
            let prefix = serde_json::to_value(location(expected)?.entry.path).map_err(|_| FileError::StorageIntegrity)?;
            let evidence = serde_json::json!({"directory_binding_retirement":proof,"retired_at":retired_at});
            if start { self.store.start_effect(intent, &evidence)?; }
            PostgresLocalFileStore::retire_directory_permission_tree(tx, expected, &prefix, retired_at, proof.through_sequence)?;
            if intent.state == LocalFileEffectState::Applied {
                return intent.receipt.clone().ok_or(FileError::StorageIntegrity);
            }
            let receipt = LocalFileEffectReceipt { operation_id: intent.operation_id.clone(), state: LocalFileEffectState::Applied,
                accepted_sequence: intent.accepted_sequence, failure: None, entry: None, recycle_id: None };
            PostgresLocalFileStore::finish(tx, intent, &receipt, &evidence)?;
            Ok(receipt)
        })
    }

    pub fn register_directory_binding(&self, actor: &TrustedFileActor, request: &LocalFileDirectoryBindingRequest,
        now: u64) -> Result<LocalFileDirectoryBindingReceipt, FileError> {
        self.register_directory_binding_attempt(actor, request, now).map_err(RequestAttemptFailure::error)
    }
    pub(super) fn register_directory_binding_attempt(&self, actor: &TrustedFileActor,
        request: &LocalFileDirectoryBindingRequest, now: u64) -> RequestAttempt<LocalFileDirectoryBindingReceipt> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied.into()); }
        validate_operation(&request.operation_id)?;
        in_phase(RequestPhase::Qualification, request.validate().map_err(|_| FileError::InvalidRequest))?;
        let digest = hex(&Sha256::digest(serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?));
        if let Some(stored) = self.store.load(&actor.task_owner(), &request.operation_id)? {
            if stored.request_digest != digest { return Err(FileError::Conflict.into()); }
            return self.lookup_directory_binding(actor, &request.operation_id)?.ok_or(FileError::EffectUncertain.into());
        }
        let (mut entry, root) = in_phase(RequestPhase::Qualification, (|| -> Result<_, FileError> {
            let entry = self.resolve(actor, &request.directory_ref, now)?;
            if !entry.snapshot.directory || object_revision(entry.snapshot) != request.expected_revision {
                return Err(FileError::Conflict);
            }
            let root = self.root(&entry.root_id)?;
            if root.source_kind != crate::RootSourceKind::MappedDrive { return Err(FileError::Unavailable); }
            Ok((entry, root))
        })())?;
        let observation = in_phase(RequestPhase::IndependentPermissionMaintenance,
            self.start_directory_permission_observation(&root))?;
        let native = in_phase(RequestPhase::IndependentPermissionMaintenance, self.open_directory(actor, &root, &entry))?;
        let actual: StoredSnapshot = in_phase(RequestPhase::IndependentPermissionMaintenance,
            native.snapshot().map(StoredSnapshot::from).map_err(FileError::from))?;
        in_phase(RequestPhase::Qualification, if actual.identity == entry.snapshot.identity
            && actual.creation_time == entry.snapshot.creation_time && object_revision(actual) == request.expected_revision {
            Ok(())
        } else { Err(FileError::StaleReference) })?;
        in_phase(RequestPhase::IndependentPermissionMaintenance,
            self.observed_permission_facts(actor, &root, &[&entry], observation))?;
        in_phase(RequestPhase::IndependentPermissionMaintenance, self.flush_permission_invalidations(actor))?;
        drop(native);
        let (binding, previous) = in_phase(RequestPhase::Qualification, (|| -> Result<_, FileError> {
        let part = entry.path.last().cloned().unwrap_or(root_component(&root)?);
        let birth = part.creation_time.filter(|value| *value > 0).ok_or(FileError::Unavailable)?;
        let key = physical_key(&part).ok_or(FileError::Unavailable)?;
        let previous = self.store.directory_facts(&entry.root_id, entry.generation, std::slice::from_ref(&key))?.remove(&key);
        if previous.as_ref().is_some_and(|old| !old.confirmed() || old.state != "active" || old.permission_current()) {
            return Err(FileError::Conflict);
        }
        entry.directory_bindings.clear(); entry.root_publication = None;
        let binding = DirectoryPublication {
            anchor_id: previous.as_ref().map(|old| Ok(old.anchor_id.clone())).unwrap_or_else(token)?,
            root_id: entry.root_id.clone(), root_generation: entry.generation, physical_key: key,
            binding_json: serde_json::to_value(DirectoryIdentity { version: 1, identity: part.identity, creation_time: birth })
                .map_err(|_| FileError::StorageIntegrity)?,
            directory: true, location_revision: previous.as_ref().map_or(Some(1), |old| old.location_revision.checked_add(1))
                .filter(|value| *value <= i64::MAX as u64).ok_or(FileError::LimitExceeded)?,
            location_json: serde_json::to_value(DirectoryLocation { version: 1, entry: entry.clone(), display_name: request.display_name.clone(),
                registered_sequence: None })
                .map_err(|_| FileError::StorageIntegrity)?,
            state: "active".into(), published: previous.as_ref().is_some_and(|old| old.published),
            publication_epoch: previous.as_ref().map_or(0, |old| old.publication_epoch),
            sharing_stopped: previous.as_ref().is_some_and(|old| old.sharing_stopped),
            sharing_revision: previous.as_ref().map_or(1, |old| old.sharing_revision),
            pending_catalog_actor: Some(actor.task_owner()), pending_catalog_operation: Some(request.operation_id.clone()),
            permission_binding_version: 1, permission_path_key: Some(path_key(&entry.path)?), permission_retired_at: None,
        };
        Ok((binding, previous))
        })())?;
        let intent = in_phase(RequestPhase::OwnPrepare, self.store.prepare(&StoredIntent {
            actor_binding: actor.task_owner(), operation_id: request.operation_id.clone(),
            request_digest: digest, payload: serde_json::json!({"directory_binding":binding}), state: LocalFileEffectState::Prepared,
            receipt: None, accepted_sequence: None }))?;
        if intent.receipt.is_some() || intent.state != LocalFileEffectState::Prepared {
            return self.lookup_directory_binding(actor, &request.operation_id)?.ok_or(FileError::EffectUncertain.into());
        }
        let result = self.with_ordered_file_effect(actor, &intent, |admitted| {
            // The loc and its original Applied receipt share this admitted FIFO
            // sequence. A proof captured before this turn cannot retire it.
            let registered = registered_binding(&binding, admitted.accepted_sequence)?;
            self.authorization.fenced_root_change(actor, true, &mut || {
                self.store.with_effect_transaction(|tx| {
                    crate::storage::catalog_lock(tx)?;
                    root_lock(tx, &entry.root_id)?;
                    let current_root = PostgresLocalFileStore::load_root(tx, &entry.root_id)?;
                    if current_root != root { return Err(FileError::StaleReference); }
                    let _effect = self.effect.lock().map_err(|_| FileError::Unavailable)?;
                    let current: StoredSnapshot = self.open_directory(actor, &root, &entry)?.snapshot()?.into();
                    if object_revision(current) != request.expected_revision { return Err(FileError::StaleReference); }
                    let current_record = self.store.directory_facts(&entry.root_id, entry.generation,
                        std::slice::from_ref(&binding.physical_key))?.remove(&binding.physical_key);
                    if current_record != previous { return Err(FileError::Conflict); }
                    self.store.start_effect(admitted, &serde_json::json!({"directory_binding":registered}))?;
                    PostgresLocalFileStore::set_directory_permission(tx, previous.as_ref(), &registered)?;
                    let effect = LocalFileEffectReceipt { operation_id: request.operation_id.clone(), state: LocalFileEffectState::Applied,
                        accepted_sequence: admitted.accepted_sequence, failure: None, entry: None, recycle_id: None };
                    PostgresLocalFileStore::finish(tx, admitted, &effect, &serde_json::json!({"directory_binding":registered}))?;
                    Ok(effect)
                })
            })
        });
        if let Err(error) = result {
            if !self.store.load(&intent.actor_binding, &intent.operation_id)?
                .is_some_and(|stored| stored.state == LocalFileEffectState::Applied) {
                return Err(RequestAttemptFailure::at(RequestPhase::OrderedEffect, error));
            }
        }
        in_phase(RequestPhase::OrderedEffect,
            self.lookup_directory_binding(actor, &request.operation_id)?.ok_or(FileError::EffectUncertain))
    }

    pub fn lookup_directory_binding(&self, actor: &TrustedFileActor, operation: &str)
        -> Result<Option<LocalFileDirectoryBindingReceipt>, FileError> {
        self.check_actor(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        let Some(intent) = self.store.load(&actor.task_owner(), operation)? else { return Ok(None); };
        if let Some(rejected) = request_admission::directory_binding_rejection(&intent)? { return Ok(Some(rejected)); }
        let original: DirectoryPublication = serde_json::from_value(intent.payload.get("directory_binding")
            .cloned().ok_or(FileError::InvalidRequest)?).map_err(|_| FileError::StorageIntegrity)?;
        let effect = self.lookup_effect(actor, operation)?.ok_or(FileError::StorageIntegrity)?;
        if self.permission_observations_incomplete.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Some(LocalFileDirectoryBindingReceipt { effect, catalog_state: LocalFileDirectoryCatalogState::Pending, target: None }));
        }
        let mut target = None;
        let mut retired = false;
        if effect.state == LocalFileEffectState::Applied {
            let original = registered_binding(&original, effect.accepted_sequence)?;
            for attempt in 0..2 {
                let acknowledged = self.authorization.fenced_directory_publication_ack(actor, &mut |catalog| {
                    let stored = self.store.load(&intent.actor_binding, &intent.operation_id)?.ok_or(FileError::StorageIntegrity)?;
                    if stored.state != LocalFileEffectState::Applied || stored.request_digest != intent.request_digest
                        || stored.payload != intent.payload || stored.receipt.as_ref() != Some(&effect) {
                        return Err(FileError::Conflict);
                    }
                    let Some(current) = self.store.directory_publication(&original.anchor_id)? else { return Ok(()); };
                    let root = self.root(&current.root_id)?;
                    if location(&current)?.registered_sequence.is_none() { return Ok(()); }
                    let mut qualified = current.clone();
                    qualified.pending_catalog_actor = original.pending_catalog_actor.clone();
                    qualified.pending_catalog_operation = original.pending_catalog_operation.clone();
                    let available = self.permission_current(&current)?;
                    if qualified != original || !available
                        || root.source_kind != crate::RootSourceKind::MappedDrive || root.security_generation != current.root_generation {
                        let acknowledged_original = current.pending_catalog_actor.as_deref() != Some(intent.actor_binding.as_str())
                            || current.pending_catalog_operation.as_deref() != Some(operation);
                        retired = acknowledged_original && (current.permission_retired_at.is_some()
                            || current.location_revision != original.location_revision || current.binding_json != original.binding_json
                            || current.root_id != original.root_id || current.root_generation != original.root_generation
                            || (current.permission_current() && !available)
                            || root.source_kind != crate::RootSourceKind::MappedDrive || root.security_generation != current.root_generation);
                        return Ok(());
                    }
                    let candidate = publications::directory_target(&root, &current)?;
                    if !publications::catalog_contains(catalog, &candidate) { return Ok(()); }
                    if !current.confirmed() {
                        if current.pending_catalog_actor.as_deref() != Some(intent.actor_binding.as_str())
                            || current.pending_catalog_operation.as_deref() != Some(operation) { return Ok(()); }
                        self.store.acknowledge_directory_permission(&current, &intent.actor_binding, operation)?;
                    }
                    target = Some(candidate);
                    Ok(())
                });
                if acknowledged.is_err() { target = None; }
                if target.is_some() || retired || attempt != 0 { break; }
                let recovered = self.recover_publication_operation(actor, &intent, &effect, &mut || {
                    let current = self.store.directory_publication(&original.anchor_id)?;
                    Ok(current.as_ref().is_some_and(|current| current == &original)
                        && self.permission_current(&original)? && !self.root_is_quarantined(&self.root(&original.root_id)?)?)
                });
                if !matches!(recovered, Ok(true)) { break; }
            }
        }
        Ok(Some(LocalFileDirectoryBindingReceipt { effect, catalog_state: if target.is_some() {
            LocalFileDirectoryCatalogState::Confirmed
        } else if retired { LocalFileDirectoryCatalogState::Retired }
        else { LocalFileDirectoryCatalogState::Pending }, target }))
    }
}
