//! Passive ownership and initialization proof, not transfer/task state.
use std::ffi::OsStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::received_cache::{MAX_SLOT_BYTES, encode_manifest_slot, plan_manifest_slots};
use super::{journal::{Journal, RecordError, RecordStorage}, recovery::Entity,
    platform::{NativeError, NativeFiles, RemoteFile, RemotePrivateDirectory, WorkerRecord, entity, require_cold_entity}};

const SLOT_NAMES: [&str; 2] = ["manifest-0.slot", "manifest-1.slot"];
const MAX_ANCHOR_BYTES: u64 = 4096;
const RANGE: usize = 1_048_576;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Binding { owner: String, parent: Entity, slots: [Entity; 2] }

#[derive(Serialize, Deserialize)]
enum AnchorEvent { Bound(Binding), Initialized }

#[derive(Default)]
struct AnchorFacts { binding: Option<Binding>, initialized: bool }

impl AnchorFacts {
    fn apply(&mut self, event: AnchorEvent) -> Result<(), RecordError> {
        match event {
            AnchorEvent::Bound(binding) if self.binding.is_none() && !self.initialized
                && !binding.owner.is_empty() && binding.owner.len() <= 256 => self.binding = Some(binding),
            AnchorEvent::Initialized if self.binding.is_some() && !self.initialized => self.initialized = true,
            _ => return Err(RecordError::Quarantined),
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Observation { anchor: Entity, binding: Binding, version: Option<(u64, [u8; 32])> }

#[derive(Default)]
pub(super) enum ManifestAccess {
    #[default]
    Unloaded,
    Loaded(Observation),
    Failed,
}

struct HeldManifest {
    journal: Journal<WorkerRecord>,
    anchor: Entity,
    facts: AnchorFacts,
    parent: RemotePrivateDirectory,
    slots: [RemoteFile; 2],
}

pub(super) fn manifest_id(owner: &str) -> Result<String, RecordError> {
    if owner.is_empty() || owner.len() > 256 { return Err(RecordError::Invalid); }
    let bytes = serde_json::to_vec(&("yichen.remote-client.cache-manifest-owner.v1", owner))
        .map_err(|_| RecordError::Invalid)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl HeldManifest {
    fn open(native: &NativeFiles, owner: &str, id: &str, allow_create: bool) -> Result<Self, RecordError> {
        match native.cache_anchor(id, false) {
            Ok(storage) => {
                if storage.length()? > MAX_ANCHOR_BYTES { return Err(RecordError::Quarantined); }
                let anchor = storage.entity().clone();
                let mut facts = AnchorFacts::default();
                let journal = Journal::recover(storage, |event| facts.apply(event))?;
                let binding = facts.binding.as_ref().ok_or(RecordError::Quarantined)?;
                if binding.owner != owner { return Err(RecordError::Quarantined); }
                require_cold_entity(&binding.parent).map_err(unavailable)?;
                for expected in &binding.slots { require_cold_entity(expected).map_err(unavailable)?; }
                let (_, parent, _) = native.cache_parent(owner, false).map_err(unavailable)?;
                if entity(parent.snapshot().map_err(unavailable)?).map_err(unavailable)? != binding.parent {
                    return Err(RecordError::Quarantined);
                }
                let slots = [parent.open_staging(OsStr::new(SLOT_NAMES[0])).map_err(unavailable)?,
                    parent.open_staging(OsStr::new(SLOT_NAMES[1])).map_err(unavailable)?];
                let held = Self { journal, anchor, facts, parent, slots };
                held.verify()?;
                Ok(held)
            }
            Err(NativeError::NotFound) if allow_create => {
                // FILE_CREATE only: an existing directory with missing proof is never adopted.
                let (_, parent, _) = native.create_cache_parent(owner).map_err(unavailable)?;
                let slots = [parent.create_staging(SLOT_NAMES[0]).map_err(unavailable)?,
                    parent.create_staging(SLOT_NAMES[1]).map_err(unavailable)?];
                let binding = Binding { owner: owner.into(), parent: entity(parent.snapshot().map_err(unavailable)?).map_err(unavailable)?,
                    slots: [entity(slots[0].snapshot().map_err(unavailable)?).map_err(unavailable)?,
                        entity(slots[1].snapshot().map_err(unavailable)?).map_err(unavailable)?] };
                let storage = native.cache_anchor(id, true).map_err(unavailable)?;
                let anchor = storage.entity().clone();
                let mut journal = Journal::create(storage)?;
                journal.append(&AnchorEvent::Bound(binding.clone()))?;
                Ok(Self { journal, anchor, facts: AnchorFacts { binding: Some(binding), initialized: false }, parent, slots })
            }
            Err(error) => Err(unavailable(error)),
        }
    }

    fn verify(&self) -> Result<(), RecordError> {
        let binding = self.facts.binding.as_ref().ok_or(RecordError::Quarantined)?;
        if entity(self.parent.snapshot().map_err(unavailable)?).map_err(unavailable)? != binding.parent {
            return Err(RecordError::Quarantined);
        }
        for (slot, expected) in self.slots.iter().zip(&binding.slots) {
            let snapshot = slot.snapshot().map_err(unavailable)?;
            if snapshot.directory || snapshot.length > MAX_SLOT_BYTES as u64
                || entity(snapshot).map_err(unavailable)? != *expected { return Err(RecordError::Quarantined); }
        }
        Ok(())
    }

    fn read_slot(&mut self, index: usize) -> Result<Vec<u8>, RecordError> {
        self.verify()?;
        let snapshot = self.slots[index].snapshot().map_err(unavailable)?;
        let mut bytes = Vec::with_capacity(snapshot.length as usize);
        while bytes.len() < snapshot.length as usize {
            let length = (snapshot.length as usize - bytes.len()).min(RANGE);
            let part = self.slots[index].read_range(snapshot, bytes.len() as u64, length as u32).map_err(unavailable)?;
            if part.len() != length { return Err(RecordError::Quarantined); }
            bytes.extend_from_slice(&part);
        }
        self.verify()?;
        if self.slots[index].snapshot().map_err(unavailable)? != snapshot { return Err(RecordError::Quarantined); }
        Ok(bytes)
    }

    fn observe(&self, first: &[u8], second: &[u8]) -> Result<Observation, RecordError> {
        let plan = plan_manifest_slots(Some(first), Some(second)).map_err(|_| RecordError::Quarantined)?;
        validate_phase(self.facts.initialized, plan.latest.is_some())?;
        Ok(Observation { anchor: self.anchor.clone(), binding: self.facts.binding.clone().ok_or(RecordError::Quarantined)?,
            version: plan.latest.map(|slot| (slot.sequence, Sha256::digest(slot.payload).into())) })
    }
}

impl ManifestAccess {
    pub(super) fn load(&mut self, native: &NativeFiles, owner: &str) -> Result<Option<Vec<u8>>, RecordError> {
        if matches!(self, Self::Failed) { return Err(RecordError::Quarantined); }
        let previous = match self { Self::Loaded(value) => Some(value.clone()), _ => None };
        *self = Self::Failed;
        let id = manifest_id(owner)?;
        let _operation = native.admit_operation(&id).map_err(unavailable)?;
        let mut held = HeldManifest::open(native, owner, &id, previous.is_none())?;
        let first = held.read_slot(0)?;
        let second = held.read_slot(1)?;
        let observed = held.observe(&first, &second)?;
        if previous.as_ref().is_some_and(|old| old != &observed) { return Err(RecordError::Quarantined); }
        let plan = plan_manifest_slots(Some(&first), Some(&second)).map_err(|_| RecordError::Quarantined)?;
        let payload = plan.latest.map(|slot| slot.payload.to_vec());
        *self = Self::Loaded(observed);
        Ok(payload)
    }

    pub(super) fn replace(&mut self, native: &NativeFiles, owner: &str, payload: &[u8]) -> Result<(), RecordError> {
        let Self::Loaded(expected) = std::mem::replace(self, Self::Failed) else { return Err(RecordError::Quarantined); };
        let id = manifest_id(owner)?;
        let _operation = native.admit_operation(&id).map_err(unavailable)?;
        let mut held = HeldManifest::open(native, owner, &id, false)?;
        let first = held.read_slot(0)?;
        let second = held.read_slot(1)?;
        if held.observe(&first, &second)? != expected { return Err(RecordError::Quarantined); }
        let (replacement_slot, next_sequence) = {
            let plan = plan_manifest_slots(Some(&first), Some(&second)).map_err(|_| RecordError::Quarantined)?;
            (plan.replacement_slot, plan.next_sequence)
        };
        let encoded = encode_manifest_slot(next_sequence, payload).map_err(|_| RecordError::Limited)?;
        if !held.facts.initialized {
            held.journal.append(&AnchorEvent::Initialized)?;
            held.facts.initialized = true;
        }
        for (index, bytes) in encoded.chunks(RANGE).enumerate() {
            held.verify()?;
            // Normal-6 Write includes sync_all before its successful reply.
            held.slots[replacement_slot].write_range((index * RANGE) as u64, bytes).map_err(unavailable)?;
        }
        let actual = held.read_slot(replacement_slot)?;
        if actual != encoded { return Err(RecordError::Quarantined); }
        let (first, second) = if replacement_slot == 0 { (actual, second) } else { (first, actual) };
        let observed = held.observe(&first, &second)?;
        if observed.version != Some((next_sequence, Sha256::digest(payload).into())) { return Err(RecordError::Quarantined); }
        *self = Self::Loaded(observed);
        Ok(())
    }
}

fn unavailable(_: NativeError) -> RecordError { RecordError::Unavailable }

fn validate_phase(initialized: bool, has_manifest: bool) -> Result<(), RecordError> {
    if initialized != has_manifest { return Err(RecordError::Quarantined); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory(Vec<u8>);
    impl RecordStorage for Memory {
        fn length(&self) -> Result<u64, RecordError> { Ok(self.0.len() as u64) }
        fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
            self.0.get(offset as usize..offset as usize + length as usize)
                .map(<[u8]>::to_vec).ok_or(RecordError::Unavailable)
        }
        fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
            if offset != self.0.len() as u64 { return Err(RecordError::Quarantined); }
            self.0.extend_from_slice(bytes);
            Ok(())
        }
    }

    fn binding() -> Binding {
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let entity = |id| Entity { volume: 1, id: [id; 16], birth: 1 };
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let entity = |id| Entity::fixture(1, id);
        Binding { owner: "native-owner".into(), parent: entity(1), slots: [entity(2), entity(3)] }
    }

    #[test]
    fn cache_anchor_has_only_bound_then_initialized_and_torn_intent_never_proves_virgin() {
        let mut facts = AnchorFacts::default();
        assert_eq!(facts.apply(AnchorEvent::Initialized), Err(RecordError::Quarantined));
        let mut journal = Journal::create(Memory::default()).unwrap();
        journal.append(&AnchorEvent::Bound(binding())).unwrap();
        let bound_bytes = journal.into_storage().0;
        let mut recovered = AnchorFacts::default();
        let mut journal = Journal::recover(Memory(bound_bytes.clone()), |event| recovered.apply(event)).unwrap();
        assert_eq!(recovered.binding, Some(binding()));
        assert!(!recovered.initialized);
        journal.append(&AnchorEvent::Initialized).unwrap();
        let complete = journal.into_storage().0;
        assert!(complete.len() < MAX_ANCHOR_BYTES as usize);
        for cut in bound_bytes.len() + 1..complete.len() {
            let mut facts = AnchorFacts::default();
            assert!(Journal::recover(Memory(complete[..cut].to_vec()), |event| facts.apply(event)).is_err());
        }
        let mut facts = AnchorFacts::default();
        Journal::recover(Memory(complete), |event| facts.apply(event)).unwrap();
        assert!(facts.initialized);
        assert_eq!(facts.apply(AnchorEvent::Initialized), Err(RecordError::Quarantined));
        assert_eq!(facts.apply(AnchorEvent::Bound(binding())), Err(RecordError::Quarantined));
    }

    #[test]
    fn cache_manifest_virgin_requires_bound_uninitialized_and_initialized_empty_is_unknown() {
        assert_eq!(validate_phase(false, false), Ok(()));
        assert_eq!(validate_phase(true, true), Ok(()));
        assert_eq!(validate_phase(true, false), Err(RecordError::Quarantined));
        assert_eq!(validate_phase(false, true), Err(RecordError::Quarantined));
        assert_ne!(manifest_id("native-owner").unwrap(), manifest_id("another-owner").unwrap());
        assert!(manifest_id("").is_err());
    }

    #[test]
    #[ignore = "requires the explicit normal-6 asset and serialized owned native slot"]
    fn owned_windows_cache_manifest_cas_and_interrupted_initialization_fail_closed() {
        use super::super::native_tests::WorkerStop;
        use std::path::PathBuf;

        let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit normal-6 worker"));
        assert!(executable.is_absolute());
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let root = workspace.join(".validation").join(format!("thin-cache-manifest-{}",
            yichen_interconnect::client::random_hex::<16>().unwrap()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert!(root.starts_with(workspace.join(".validation")));
        let (stop, native) = WorkerStop::start(&root, &executable, "cache_manifest_bound_slots");
        let mut first = ManifestAccess::default();
        assert_eq!(first.load(&native, "owner-a").unwrap(), None);
        // A cold port can recognize virgin only from the complete Bound frame.
        let mut stale = ManifestAccess::default();
        assert_eq!(stale.load(&native, "owner-a").unwrap(), None);
        first.replace(&native, "owner-a", b"original-unknown-operation").unwrap();
        assert!(stale.replace(&native, "owner-a", b"stale-overwrite").is_err());
        assert!(stale.load(&native, "owner-a").is_err());
        let mut reopened = ManifestAccess::default();
        assert_eq!(reopened.load(&native, "owner-a").unwrap().unwrap(), b"original-unknown-operation");
        reopened.replace(&native, "owner-a", b"same-original-operation-recovered").unwrap();
        let id = manifest_id("owner-a").unwrap();
        let mut held = HeldManifest::open(&native, "owner-a", &id, false).unwrap();
        // Damage the older slot: the newer complete slot must not be a fallback.
        held.slots[0].write_range(0, b"torn").unwrap();
        drop(held);
        assert!(ManifestAccess::default().load(&native, "owner-a").is_err());

        let mut empty = ManifestAccess::default();
        assert_eq!(empty.load(&native, "owner-b").unwrap(), None);
        let id = manifest_id("owner-b").unwrap();
        let mut held = HeldManifest::open(&native, "owner-b", &id, false).unwrap();
        held.journal.append(&AnchorEvent::Initialized).unwrap();
        drop(held);
        assert!(ManifestAccess::default().load(&native, "owner-b").is_err());

        native.create_cache_parent("orphan-owner").unwrap();
        assert!(ManifestAccess::default().load(&native, "orphan-owner").is_err());
        drop(native);
        stop.finish();
    }
}
