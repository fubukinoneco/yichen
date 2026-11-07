//! Request-local indexing of routes already proved by native reads.
use super::*;
use super::directory_binding::{DirectoryPermissionObservation, path_key};
use super::publications::{location, physical_key};
use crate::directory_publication::DirectoryPublication;

type EntityProof = (String, i64);
type ComponentProof = (Vec<u16>, EntityProof);

#[derive(Clone, Copy)]
struct ObservedRoute<'a> {
    path: &'a [BoundComponent],
    part: &'a BoundComponent,
}
struct RouteNode<'a> {
    observed: ObservedRoute<'a>,
    children: BTreeMap<ComponentProof, usize>,
    names: usize,
}
struct NameNode {
    children: BTreeMap<Vec<u16>, usize>,
    digest: Option<String>,
}

pub(super) struct DirectoryObservationIndex<'a> {
    root_id: String,
    generation: u64,
    routes: Vec<ObservedRoute<'a>>,
    by_path: BTreeMap<String, Vec<usize>>,
    by_entity: BTreeMap<String, Vec<usize>>,
}

fn entity_proof(part: &BoundComponent) -> Result<EntityProof, FileError> {
    Ok((identity_anchor(part.identity), part.creation_time.filter(|birth| *birth > 0).ok_or(FileError::Unavailable)?))
}
fn same_names(left: &[BoundComponent], right: &[BoundComponent]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a.name == b.name)
}
fn add_path<'a>(by_path: &mut BTreeMap<String, Vec<usize>>, nodes: &[RouteNode<'a>],
    index: usize, digest: String) -> Result<(), FileError> {
    let routes = by_path.entry(digest).or_default();
    if routes.first().is_some_and(|previous| !same_names(nodes[*previous].observed.path, nodes[index].observed.path)) {
        return Err(FileError::StorageIntegrity);
    }
    routes.push(index);
    Ok(())
}
fn add_entity(by_entity: &mut BTreeMap<String, (EntityProof, Vec<usize>)>, index: usize,
    proof: EntityProof, digest: String) -> Result<(), FileError> {
    let (previous, routes) = by_entity.entry(digest).or_insert_with(|| (proof.clone(), Vec::new()));
    if *previous != proof { return Err(FileError::StorageIntegrity); }
    routes.push(index);
    Ok(())
}

impl<'a> DirectoryObservationIndex<'a> {
    pub(super) fn new(root_id: &str, generation: u64, root_part: &'a BoundComponent, entries: &[&'a BoundEntry])
        -> Result<Self, FileError> {
        Self::with_hashers(root_id, generation, root_part, entries, false, path_key,
            |part| physical_key(part).ok_or(FileError::Unavailable))
    }
    pub(super) fn for_owner_observation(root_id: &str, generation: u64, root_part: &'a BoundComponent, entries: &[&'a BoundEntry])
        -> Result<Self, FileError> {
        Self::with_hashers(root_id, generation, root_part, entries, true, path_key,
            |part| physical_key(part).ok_or(FileError::Unavailable))
    }
    fn with_hashers(root_id: &str, generation: u64, root_part: &'a BoundComponent, entries: &[&'a BoundEntry],
        known_prefix_only: bool,
        mut hash_path: impl FnMut(&[BoundComponent]) -> Result<String, FileError>,
        mut hash_entity: impl FnMut(&BoundComponent) -> Result<String, FileError>) -> Result<Self, FileError> {
        if root_id.is_empty() || generation == 0 || entries.iter().any(|entry| entry.root_id != root_id || entry.generation != generation) {
            return Err(FileError::StaleReference);
        }
        let root_proof = entity_proof(root_part)?;
        let root_digest = hash_entity(root_part)?;
        let mut physical = BTreeMap::from([(root_digest.clone(), (root_proof.clone(), Vec::new()))]);
        let mut entity_digests = BTreeMap::from([(root_proof, root_digest.clone())]);
        let mut paths = BTreeMap::new();
        let mut nodes = vec![RouteNode { observed: ObservedRoute { path: &[], part: root_part }, children: BTreeMap::new(), names: 0 }];
        let mut names = vec![NameNode { children: BTreeMap::new(), digest: None }];
        if !entries.is_empty() {
            names[0].digest = Some(hash_path(&[])?);
            add_path(&mut paths, &nodes, 0, names[0].digest.clone().ok_or(FileError::StorageIntegrity)?)?;
            physical.get_mut(&root_digest).ok_or(FileError::StorageIntegrity)?.1.push(0);
        }
        for entry in entries {
            let count = entry.path.len().saturating_sub(usize::from(!entry.snapshot.directory));
            let mut parent = 0;
            for depth in 0..count {
                let part = &entry.path[depth];
                // Personal metadata may omit birth. Neither that node nor its
                // descendants can prove a shared location change.
                if known_prefix_only && part.creation_time.is_none_or(|birth| birth <= 0) { break; }
                let proof = entity_proof(part)?;
                let component = (part.name.clone(), proof.clone());
                if let Some(index) = nodes[parent].children.get(&component) {
                    parent = *index;
                    continue;
                }
                let path = &entry.path[..=depth];
                let parent_names = nodes[parent].names;
                let name_index = if let Some(index) = names[parent_names].children.get(&part.name) { *index } else {
                    let index = names.len();
                    names.push(NameNode { children: BTreeMap::new(), digest: Some(hash_path(path)?) });
                    names[parent_names].children.insert(part.name.clone(), index);
                    index
                };
                let index = nodes.len();
                nodes.push(RouteNode { observed: ObservedRoute { path, part }, children: BTreeMap::new(), names: name_index });
                nodes[parent].children.insert(component, index);
                add_path(&mut paths, &nodes, index, names[name_index].digest.clone().ok_or(FileError::StorageIntegrity)?)?;
                let digest = if let Some(digest) = entity_digests.get(&proof) { digest.clone() } else {
                    let digest = hash_entity(part)?;
                    entity_digests.insert(proof.clone(), digest.clone());
                    digest
                };
                add_entity(&mut physical, index, proof, digest)?;
                parent = index;
            }
        }
        Ok(Self { root_id: root_id.into(), generation,
            routes: nodes.into_iter().map(|node| node.observed).collect(), by_path: paths,
            by_entity: physical.into_iter().map(|(digest, (_, routes))| (digest, routes)).collect() })
    }
    pub(super) fn path_keys(&self) -> Vec<String> { self.by_path.keys().cloned().collect() }
    pub(super) fn physical_keys(&self) -> Vec<String> { self.by_entity.keys().cloned().collect() }

    pub(super) fn contradicts(&self, fact: &DirectoryPublication, observation: Option<DirectoryPermissionObservation>)
        -> Result<bool, FileError> {
        let Some(observation) = observation else { return Ok(false); };
        if fact.root_id != self.root_id || fact.root_generation != self.generation { return Err(FileError::StaleReference); }
        let stored = location(fact)?;
        if stored.registered_sequence.is_none_or(|sequence| sequence > observation.through_sequence) { return Ok(false); }
        let mut candidates = BTreeSet::new();
        if let Some(routes) = self.by_path.get(fact.permission_path_key.as_deref().ok_or(FileError::StorageIntegrity)?) {
            candidates.extend(routes.iter().copied());
        }
        if let Some(routes) = self.by_entity.get(&fact.physical_key) { candidates.extend(routes.iter().copied()); }
        let mut changed = false;
        for index in candidates {
            let observed = &self.routes[index];
            let same_route = same_names(&stored.entry.path, observed.path);
            let same_entity = stored.entry.snapshot.identity == observed.part.identity
                && Some(stored.entry.snapshot.creation_time) == observed.part.creation_time;
            if !same_route && !same_entity { return Err(FileError::StorageIntegrity); }
            if stored.entry.path != observed.path || stored.entry.snapshot.identity != observed.part.identity
                || Some(stored.entry.snapshot.creation_time) != observed.part.creation_time { changed = true; }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::publications::{DirectoryIdentity, DirectoryLocation};
    use std::cell::Cell;

    fn component(name: &str, id: u16) -> BoundComponent {
        let mut file_id = [0; 16]; file_id[..2].copy_from_slice(&id.to_le_bytes());
        BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id } }
    }
    fn entry(path: Vec<BoundComponent>, root: &BoundComponent, directory: bool) -> BoundEntry {
        let leaf = path.last().unwrap_or(root);
        BoundEntry { root_id: "root".into(), generation: 1,
            snapshot: StoredSnapshot { identity: leaf.identity, directory, length: 8,
                creation_time: leaf.creation_time.unwrap_or(1), last_write_time: 1, change_time: 1, attributes: if directory { 0x10 } else { 0x20 } },
            path, directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn fact(path: Vec<BoundComponent>, root: &BoundComponent, sequence: Option<u64>) -> DirectoryPublication {
        let entry = entry(path, root, true); let leaf = entry.path.last().unwrap_or(root);
        DirectoryPublication { anchor_id: format!("{:064x}", leaf.creation_time.unwrap()), root_id: "root".into(), root_generation: 1,
            physical_key: physical_key(leaf).unwrap(), directory: true,
            binding_json: serde_json::to_value(DirectoryIdentity { version: 1, identity: leaf.identity, creation_time: leaf.creation_time.unwrap() }).unwrap(),
            location_revision: 1, permission_path_key: Some(path_key(&entry.path).unwrap()),
            location_json: serde_json::to_value(DirectoryLocation { version: 1, entry, display_name: "Directory".into(), registered_sequence: sequence }).unwrap(),
            state: "active".into(), published: false, publication_epoch: 0, sharing_stopped: false, sharing_revision: 1,
            pending_catalog_actor: None, pending_catalog_operation: None, permission_binding_version: 1, permission_retired_at: None }
    }
    fn observed_paths(entry: &BoundEntry) -> impl Iterator<Item = &[BoundComponent]> {
        let count = entry.path.len().saturating_sub(usize::from(!entry.snapshot.directory));
        (0..=count).map(move |depth| &entry.path[..depth])
    }
    fn legacy_contradiction(fact: &DirectoryPublication, root: &BoundComponent, entries: &[&BoundEntry],
        observation: Option<DirectoryPermissionObservation>, path_calls: &Cell<usize>, physical_calls: &Cell<usize>) -> Result<bool, FileError> {
        let Some(observation) = observation else { return Ok(false); };
        if location(fact)?.registered_sequence.is_none_or(|sequence| sequence > observation.through_sequence) { return Ok(false); }
        let stored = location(fact)?;
        for entry in entries { for path in observed_paths(entry) {
            let part = path.last().unwrap_or(root);
            physical_calls.set(physical_calls.get() + 1);
            let same_entity = physical_key(part).as_ref() == Some(&fact.physical_key);
            path_calls.set(path_calls.get() + 1);
            let same_route = path_key(path)? == fact.permission_path_key.as_deref().ok_or(FileError::StorageIntegrity)?;
            if (same_entity || same_route) && (stored.entry.path != path || stored.entry.snapshot.identity != part.identity
                || Some(stored.entry.snapshot.creation_time) != part.creation_time) { return Ok(true); }
        } }
        Ok(false)
    }
    #[test]
    fn request_route_index_keeps_authorization_bindings_and_reduces_explicit_sha_for_256_siblings() {
        let root = component("", 900);
        let parents: Vec<_> = (1..=8).map(|id| component(&format!("parent-{id}"), id)).collect();
        let entries: Vec<_> = (0..256).map(|id| {
            let mut path = parents.clone(); path.push(component(&format!("file-{id}"), 1000 + id)); entry(path, &root, false)
        }).collect();
        let refs: Vec<_> = entries.iter().collect();
        let facts: Vec<_> = (0..=8).map(|depth| fact(parents[..depth].to_vec(), &root, Some(7))).collect();
        let old_paths = Cell::new(0); let old_physical = Cell::new(1);
        let mut old_path_keys = BTreeSet::new(); let mut old_physical_keys = BTreeSet::from([physical_key(&root).unwrap()]);
        for entry in &entries { for path in observed_paths(entry) {
            old_paths.set(old_paths.get() + 1); old_path_keys.insert(path_key(path).unwrap());
            if let Some(part) = path.last() { old_physical.set(old_physical.get() + 1); old_physical_keys.insert(physical_key(part).unwrap()); }
        } }
        let observation = Some(DirectoryPermissionObservation { through_sequence: 10 });
        let old_output: Vec<_> = facts.iter().map(|fact| legacy_contradiction(fact, &root, &refs, observation, &old_paths, &old_physical).unwrap()).collect();
        let new_paths = Cell::new(0); let new_physical = Cell::new(0);
        let index = DirectoryObservationIndex::with_hashers("root", 1, &root, &refs, false,
            |path| { new_paths.set(new_paths.get() + 1); path_key(path) },
            |part| { new_physical.set(new_physical.get() + 1); physical_key(part).ok_or(FileError::Unavailable) }).unwrap();
        let new_output: Vec<_> = facts.iter().map(|fact| index.contradicts(fact, observation).unwrap()).collect();
        assert_eq!(old_output, new_output); assert!(new_output.iter().all(|changed| !changed));
        assert_eq!(index.path_keys(), old_path_keys.into_iter().collect::<Vec<_>>());
        assert_eq!(index.physical_keys(), old_physical_keys.into_iter().collect::<Vec<_>>());
        assert_eq!((old_paths.get(), old_physical.get()), (23040, 22785));
        assert_eq!((new_paths.get(), new_physical.get()), (9, 9));
        let old_facts: BTreeMap<_, _> = facts.iter().zip(old_output).filter(|(_, changed)| !changed)
            .map(|(fact, _)| (fact.physical_key.clone(), fact.clone())).collect();
        let new_facts: BTreeMap<_, _> = facts.iter().zip(new_output).filter(|(_, changed)| !changed)
            .map(|(fact, _)| (fact.physical_key.clone(), fact.clone())).collect();
        for entry in &entries {
            let before = publications::bindings(entry, &old_facts, true).unwrap();
            let after = publications::bindings(entry, &new_facts, true).unwrap();
            assert_eq!(before, after); assert_eq!(after.len(), 9);
        }
        println!("directory route index fixed sample: 256 sibling files/8 ancestors/9 facts; explicit route SHA path 23040->9 physical 22785->9; identical query keys, contradictions and inherited binding output; no timing claim");
    }
    #[test]
    fn request_route_index_preserves_same_path_entity_birth_and_entity_route_contradictions() {
        let root = component("", 900); let original = component("A", 1);
        let original_fact = fact(vec![original.clone()], &root, Some(7));
        for changed in [component("A", 2), BoundComponent { creation_time: Some(2), ..original.clone() }, component("B", 1)] {
            let entries = [entry(vec![original.clone()], &root, true), entry(vec![changed], &root, true)];
            let refs: Vec<_> = entries.iter().collect();
            let index = DirectoryObservationIndex::new("root", 1, &root, &refs).unwrap();
            assert_eq!(index.routes.len(), 3, "both full observations survive deduplication");
            let fresh = Some(DirectoryPermissionObservation { through_sequence: 10 });
            assert!(index.contradicts(&original_fact, fresh).unwrap());
            assert_eq!(index.contradicts(&original_fact, fresh).unwrap(), legacy_contradiction(&original_fact, &root, &refs, fresh, &Cell::new(0), &Cell::new(0)).unwrap());
            assert!(!index.contradicts(&original_fact, None).unwrap(), "held refs are not upgraded to fresh proof");
            let new_deny = fact(vec![component("B", 1)], &root, Some(11));
            assert!(!index.contradicts(&new_deny, fresh).unwrap(), "later registration stays outside this proof boundary");
            let unknown = fact(vec![original.clone()], &root, None);
            assert!(!index.contradicts(&unknown, fresh).unwrap(), "unknown sequence is not retirement proof");
        }
        let original_child = vec![original.clone(), component("child", 3)];
        let old_child = fact(original_child.clone(), &root, Some(7));
        let entries = [entry(original_child, &root, true), entry(vec![component("A", 2), component("child", 3)], &root, true)];
        let refs: Vec<_> = entries.iter().collect();
        let index = DirectoryObservationIndex::new("root", 1, &root, &refs).unwrap();
        assert_eq!(index.routes.len(), 5, "equal child entity does not collapse distinct full ancestor proofs");
        let fresh = Some(DirectoryPermissionObservation { through_sequence: 10 });
        assert!(index.contradicts(&old_child, fresh).unwrap());
        assert_eq!(index.contradicts(&old_child, fresh).unwrap(), legacy_contradiction(&old_child, &root, &refs, fresh, &Cell::new(0), &Cell::new(0)).unwrap());
    }
    #[test]
    fn request_route_index_generation_unknown_birth_and_digest_collision_fail_closed() {
        let root = component("", 900); let current = entry(vec![component("A", 1)], &root, true);
        let mut other_generation = current.clone(); other_generation.generation = 2;
        assert!(matches!(DirectoryObservationIndex::new("root", 1, &root, &[&current, &other_generation]), Err(FileError::StaleReference)));
        let index = DirectoryObservationIndex::new("root", 1, &root, &[&current]).unwrap();
        let mut other_generation = fact(current.path.clone(), &root, Some(7)); other_generation.root_generation = 2;
        assert_eq!(index.contradicts(&other_generation, Some(DirectoryPermissionObservation { through_sequence: 10 })), Err(FileError::StaleReference));
        let mut unknown = current.clone(); unknown.path[0].creation_time = None;
        assert!(matches!(DirectoryObservationIndex::new("root", 1, &root, &[&unknown]), Err(FileError::Unavailable)));
        assert!(matches!(DirectoryObservationIndex::with_hashers("root", 1, &root, &[&current], false,
            |_| Ok("0".repeat(64)), |part| physical_key(part).ok_or(FileError::Unavailable)), Err(FileError::StorageIntegrity)));
        assert!(matches!(DirectoryObservationIndex::with_hashers("root", 1, &root, &[&current], false, path_key,
            |_| Ok("0".repeat(64))), Err(FileError::StorageIntegrity)));
        let incoming = fact(vec![component("B", 2)], &root, Some(7));
        let original_incoming = serde_json::to_value(&incoming).unwrap();
        let fresh = Some(DirectoryPermissionObservation { through_sequence: 10 });
        let path_collision = DirectoryObservationIndex::with_hashers("root", 1, &root, &[&current], false,
            |path| if path.is_empty() { path_key(path) } else { Ok(incoming.permission_path_key.clone().unwrap()) },
            |part| physical_key(part).ok_or(FileError::Unavailable)).unwrap();
        assert_eq!(path_collision.contradicts(&incoming, fresh), Err(FileError::StorageIntegrity),
            "a fact/index path digest collision is not positive location-change proof");
        let entity_collision = DirectoryObservationIndex::with_hashers("root", 1, &root, &[&current], false, path_key,
            |part| if part.name.is_empty() { physical_key(part).ok_or(FileError::Unavailable) } else { Ok(incoming.physical_key.clone()) }).unwrap();
        assert_eq!(entity_collision.contradicts(&incoming, fresh), Err(FileError::StorageIntegrity),
            "a fact/index entity digest collision is not positive location-change proof");
        let moved = entry(vec![component("moved", 2)], &root, true);
        let unrelated = entry(vec![component("unrelated", 3)], &root, true);
        let collision_after_change = DirectoryObservationIndex::with_hashers("root", 1, &root, &[&moved, &unrelated], false,
            |path| if path.last().is_some_and(|part| part.name == unrelated.path[0].name) {
                Ok(incoming.permission_path_key.clone().unwrap())
            } else { path_key(path) }, |part| physical_key(part).ok_or(FileError::Unavailable)).unwrap();
        assert_eq!(collision_after_change.contradicts(&incoming, fresh), Err(FileError::StorageIntegrity),
            "a valid earlier change cannot hide a later hash-only candidate collision");
        assert_eq!(serde_json::to_value(&incoming).unwrap(), original_incoming);
    }

    #[test]
    fn owner_observation_keeps_unknown_birth_physical_children_without_shared_proof() {
        let root = component("", 900);
        for birth in [0, -1] {
            let native = yichen_file_native::ObjectSnapshot {
                identity: yichen_file_native::ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] },
                directory: true, length: 0, creation_time: birth, last_write_time: 1, change_time: 1, attributes: 0x10,
            };
            let physical = qualify_list_metadata(vec![Ok(native)]).unwrap().remove(0).unwrap();
            let unknown_part = BoundComponent { name: "unknown".encode_utf16().collect(), identity: physical.identity,
                creation_time: (physical.creation_time > 0).then_some(physical.creation_time) };
            let mut unknown_child = entry(vec![unknown_part.clone()], &root, true); unknown_child.snapshot = physical;
            let original_physical = unknown_child.clone();
            let owner = DirectoryObservationIndex::for_owner_observation("root", 1, &root, &[&unknown_child]).unwrap();
            assert_eq!(owner.path_keys(), vec![path_key(&[]).unwrap()]);
            assert_eq!(owner.physical_keys(), vec![physical_key(&root).unwrap()]);
            assert_eq!(unknown_child, original_physical, "a page without shared facts retains its real physical child");
            assert!(matches!(DirectoryObservationIndex::new("root", 1, &root, &[&unknown_child]), Err(FileError::Unavailable)),
                "remote qualification does not inherit a grant through unknown birth");

            let known_sibling = entry(vec![component("known", 2)], &root, true);
            let below_unknown = entry(vec![unknown_part.clone(), component("child", 3)], &root, true);
            let mixed = [&unknown_child, &known_sibling, &below_unknown];
            let owner = DirectoryObservationIndex::for_owner_observation("root", 1, &root, &mixed).unwrap();
            assert_eq!(owner.routes.len(), 2, "only the known root and independent known sibling contribute proof");
            assert_eq!(mixed.len(), 3, "unknown shared qualification does not prune the owner's physical page");
            assert!(matches!(DirectoryObservationIndex::new("root", 1, &root, &mixed), Err(FileError::Unavailable)));
            let fresh = Some(DirectoryPermissionObservation { through_sequence: 10 });
            let old_unknown_part = BoundComponent { creation_time: Some(1), ..unknown_part };
            let old_unknown = fact(vec![old_unknown_part.clone()], &root, Some(7));
            let old_descendant = fact(vec![old_unknown_part, component("child", 3)], &root, Some(7));
            assert!(!owner.contradicts(&old_unknown, fresh).unwrap());
            assert!(!owner.contradicts(&old_descendant, fresh).unwrap(), "a known child below unknown ancestry is not proof");
            assert!(!owner.physical_keys().contains(&old_descendant.physical_key));
            assert!(!owner.path_keys().contains(old_unknown.permission_path_key.as_ref().unwrap()));
            let old_sibling = fact(vec![component("known", 4)], &root, Some(7));
            assert!(owner.contradicts(&old_sibling, fresh).unwrap(), "an independent known sibling still proves a change");
            assert!(!owner.contradicts(&old_sibling, None).unwrap(), "held refs never become fresh proof");
        }
    }
}
