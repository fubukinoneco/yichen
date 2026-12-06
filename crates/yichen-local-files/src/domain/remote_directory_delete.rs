use super::*;
use crate::directory_publication::DirectoryPublication;
use crate::storage::db;
use postgres::GenericClient;
use serde_json::{Value, json};

const PAGE: i64 = 512;
pub(super) const DEPENDENTS: &str = "a.root_id=$1 AND a.root_generation=$2 AND a.state IN ('active','moving','quarantined') AND (a.physical_key=$3 OR EXISTS(SELECT 1 FROM jsonb_array_elements(CASE WHEN a.directory THEN a.location_json#>'{entry,path}' ELSE a.location_json->'path' END) p WHERE p->'identity'=$4 AND p->'creation_time'=$5))";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DirectoryDeleteScopeProof {
    version: u16,
    member_revision: u64,
    policy_key_digest: String,
    metadata_digest: String,
    metadata_count: i64,
    qualified_directory_count: u64,
}

impl DirectoryDeleteScopeProof {
    pub(super) fn validate(&self) -> Result<(), FileError> {
        if self.version != 1 || self.member_revision == 0 || self.member_revision > i64::MAX as u64
            || !valid_digest(&self.policy_key_digest) || !valid_digest(&self.metadata_digest)
            || self.metadata_count < 0 || self.metadata_count > i64::from(i32::MAX)
            || self.qualified_directory_count == 0 { return Err(FileError::StorageIntegrity); }
        Ok(())
    }
    pub(super) fn matches_registered_set(&self, digest: &str, count: i64) -> bool {
        self.metadata_count == count && self.metadata_digest == digest
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn registered_page<C: GenericClient>(client: &mut C, source: &BoundEntry, after: &str)
    -> Result<Vec<Value>, FileError> {
    let generation = i64::try_from(source.generation).map_err(|_| FileError::StorageIntegrity)?;
    let key = publications::physical_key(source.path.last().ok_or(FileError::Denied)?)
        .ok_or(FileError::Unavailable)?;
    let identity = json!(source.snapshot.identity);
    let birth = json!(source.snapshot.creation_time);
    client.query(&format!("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE {DEPENDENTS} AND a.anchor_id>$6 ORDER BY a.anchor_id LIMIT $7"),
        &[&source.root_id, &generation, &key, &identity, &birth, &after, &PAGE]).map_err(db)?
        .into_iter().map(|row| Ok(row.get(0))).collect()
}

fn visit_registered_pages(mut page: impl FnMut(&str) -> Result<Vec<Value>, FileError>,
    mut visit: impl FnMut(Value) -> Result<(), FileError>) -> Result<(String, i64), FileError> {
    let mut after = String::new();
    let mut count = 0i64;
    let mut digest = Sha256::new();
    loop {
        let rows = page(&after)?;
        if rows.is_empty() { break; }
        for value in rows {
            let anchor = value["anchor_id"].as_str().filter(|anchor| valid_digest(anchor))
                .ok_or(FileError::StorageIntegrity)?;
            if anchor <= after.as_str() { return Err(FileError::StorageIntegrity); }
            after = anchor.to_owned();
            let bytes = serde_json::to_vec(&value).map_err(|_| FileError::StorageIntegrity)?;
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
            count = count.checked_add(1).ok_or(FileError::StorageIntegrity)?;
            visit(value)?;
        }
    }
    Ok((hex(&digest.finalize()), count))
}

fn visit_registered_set<C: GenericClient>(client: &mut C, source: &BoundEntry,
    visit: impl FnMut(Value) -> Result<(), FileError>) -> Result<(String, i64), FileError> {
    visit_registered_pages(|after| registered_page(client, source, after), visit)
}

pub(super) fn registered_set_fingerprint<C: GenericClient>(client: &mut C, source: &BoundEntry)
    -> Result<(String, i64), FileError> {
    visit_registered_set(client, source, |_| Ok(()))
}

fn current_relative_entry(value: &Value, source: &BoundEntry) -> Result<BoundEntry, FileError> {
    if value["state"] != "active" || !value["pending_catalog_actor"].is_null()
        || !value["pending_catalog_operation"].is_null() { return Err(FileError::Unavailable); }
    let directory = value["directory"].as_bool().ok_or(FileError::StorageIntegrity)?;
    let mut entry: BoundEntry = if directory {
        let publication: DirectoryPublication = serde_json::from_value(value.clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        publication.validate()?;
        publications::location(&publication)?.entry
    } else {
        serde_json::from_value(value["location_json"].clone()).map_err(|_| FileError::StorageIntegrity)?
    };
    let leaf = entry.path.last().ok_or(FileError::StorageIntegrity)?;
    if entry.root_id != source.root_id || entry.generation != source.generation
        || entry.snapshot.directory != directory || entry.snapshot.creation_time <= 0
        || entry.path.iter().any(|part| part.creation_time.is_none_or(|birth| birth <= 0))
        || leaf.identity != entry.snapshot.identity || leaf.creation_time != Some(entry.snapshot.creation_time)
        || value["physical_key"].as_str() != publications::physical_key(leaf).as_deref()
        || value["binding_json"]["identity"] != json!(entry.snapshot.identity)
        || value["binding_json"]["creation_time"] != entry.snapshot.creation_time {
        return Err(FileError::StorageIntegrity);
    }
    let mut positions = entry.path.iter().enumerate().filter(|(_, part)|
        part.identity == source.snapshot.identity && part.creation_time == Some(source.snapshot.creation_time));
    let offset = positions.next().map(|(offset, _)| offset).ok_or(FileError::StorageIntegrity)?;
    if positions.next().is_some() { return Err(FileError::StorageIntegrity); }
    let path: Vec<_> = source.path.iter().chain(entry.path[offset + 1..].iter()).cloned().collect();
    // Retired metadata may keep its old prefix after an applied move. A live
    // special rule cannot be transplanted to that reconstructed current route.
    if directory && value["permission_binding_version"] == 1
        && value["permission_retired_at"].is_null() && path != entry.path {
        return Err(FileError::StaleReference);
    }
    entry.path = path;
    entry.directory_bindings.clear();
    entry.root_publication = None;
    Ok(entry)
}

impl LocalFileManager {
    pub(super) fn prove_directory_delete_scope(&self, actor: &TrustedFileActor, root: &RootBinding,
        source: &BoundEntry, snapshot: &dyn LocalFileActionSnapshot) -> Result<DirectoryDeleteScopeProof, FileError> {
        if actor.is_local_owner() || !source.snapshot.directory || source.path.is_empty()
            || root.source_kind != crate::RootSourceKind::MappedDrive { return Err(FileError::Denied); }
        self.recheck_entry_batch(actor, &[source])?;
        self.refuse_private_directory_ancestor(source)?;
        let stamp = snapshot.authorize_directory_delete_inheritance(&self.target(root, source))?;
        if stamp.member_revision == 0 || snapshot.revision_key().is_empty() { return Err(FileError::Unavailable); }
        let exclusions = self.private_exclusions()?;
        let mut qualified = BTreeSet::new();
        let mut qualify = |mut entry: BoundEntry| -> Result<(), FileError> {
            Self::assert_public_entity(&exclusions, &entry.snapshot)?;
            if entry.snapshot.directory {
                self.refuse_private_directory_ancestor(&entry)?;
            } else {
                entry.path.pop().ok_or(FileError::StorageIntegrity)?;
                entry.snapshot.directory = true;
            }
            let key = hex(&Sha256::digest(serde_json::to_vec(&entry.path)
                .map_err(|_| FileError::StorageIntegrity)?));
            if qualified.contains(&key) { return Ok(()); }
            let facts = self.current_permission_facts(actor, root, &[&entry])?;
            entry.directory_bindings = publications::bindings(&entry, &facts, true)?;
            let target = self.target(root, &entry);
            if snapshot.authorize(&target, ServerFileAction::Delete)? != stamp {
                return Err(FileError::Conflict);
            }
            // Open only routes already registered in metadata, never enumerate
            // native contents. Drop all descendant caps before the sole rename.
            let directory = self.open_directory_after_binding_batch(actor, root, &entry)?;
            let actual: StoredSnapshot = directory.snapshot()?.into();
            if let Some(part) = entry.path.last() {
                if actual.identity != part.identity || Some(actual.creation_time) != part.creation_time {
                    return Err(FileError::StaleReference);
                }
            }
            self.recheck_entry_batch(actor, &[&entry])?;
            qualified.insert(key);
            Ok(())
        };
        qualify(source.clone())?;
        let (metadata_digest, metadata_count) = visit_registered_pages(|after| {
            let mut client = self.store.client()?;
            registered_page(&mut *client, source, after)
        }, |value| qualify(current_relative_entry(&value, source)?))?;
        let proof = DirectoryDeleteScopeProof { version: 1, member_revision: stamp.member_revision,
            policy_key_digest: hex(&Sha256::digest(snapshot.revision_key().as_bytes())),
            metadata_digest, metadata_count, qualified_directory_count: qualified.len() as u64 };
        proof.validate()?;
        Ok(proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, id: u8) -> BoundComponent {
        BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
    }
    fn entry(path: Vec<BoundComponent>) -> BoundEntry {
        let leaf = path.last().unwrap();
        BoundEntry { root_id: "root".into(), generation: 1, snapshot: StoredSnapshot {
            identity: leaf.identity, creation_time: leaf.creation_time.unwrap(), directory: true,
            length: 0, last_write_time: 1, change_time: 1, attributes: 0x10 }, path,
            directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn row(entry: BoundEntry, retired: bool) -> Value {
        let key = publications::physical_key(entry.path.last().unwrap()).unwrap();
        json!({"anchor_id":"a".repeat(64),"root_id":"root","root_generation":1,"physical_key":key,
            "binding_json":{"version":1,"identity":entry.snapshot.identity,"creation_time":entry.snapshot.creation_time},
            "directory":true,"location_revision":1,"permission_binding_version":1,
            "permission_path_key":directory_binding::path_key(&entry.path).unwrap(),
            "permission_retired_at":if retired { Some(10) } else { None },
            "location_json":{"version":1,"entry":entry,"display_name":"Directory","registered_sequence":1},
            "state":"active","published":false,"publication_epoch":0,"sharing_stopped":false,"sharing_revision":1,
            "pending_catalog_actor":null,"pending_catalog_operation":null})
    }
    #[test]
    fn live_rules_cannot_follow_reconstructed_lazy_positions_or_unknown_effect_rows() {
        let source = entry(vec![part("new-parent", 1), part("source", 2)]);
        let old = entry(vec![part("old-parent", 3), part("old-name", 2), part("child", 4)]);
        assert!(matches!(current_relative_entry(&row(old.clone(), false), &source), Err(FileError::StaleReference)));
        let current = current_relative_entry(&row(old.clone(), true), &source).unwrap();
        assert_eq!(current.path, vec![part("new-parent", 1), part("source", 2), part("child", 4)]);
        for state in ["moving", "quarantined"] {
            let mut value = row(old.clone(), true); value["state"] = json!(state);
            assert!(matches!(current_relative_entry(&value, &source), Err(FileError::Unavailable)));
        }
        let mut pending = row(old.clone(), true); pending["pending_catalog_actor"] = json!("b".repeat(64));
        assert!(matches!(current_relative_entry(&pending, &source), Err(FileError::Unavailable)));
        let mut unknown = row(old, true); unknown["location_json"]["entry"]["path"][0]["creation_time"] = Value::Null;
        assert!(current_relative_entry(&unknown, &source).is_err());
    }
    #[test]
    fn scope_proof_is_constant_and_original_metadata_set_must_match() {
        let mut proof = DirectoryDeleteScopeProof { version: 1, member_revision: 7,
            policy_key_digest: "a".repeat(64), metadata_digest: "b".repeat(64), metadata_count: 4097,
            qualified_directory_count: 4097 };
        assert!(proof.validate().is_ok());
        assert!(proof.matches_registered_set(&"b".repeat(64), 4097));
        assert!(!proof.matches_registered_set(&"c".repeat(64), 4097));
        assert!(!proof.matches_registered_set(&"b".repeat(64), 4098));
        let before = serde_json::to_vec(&proof).unwrap().len();
        proof.metadata_count = 100_000; proof.qualified_directory_count = 100_000;
        assert!(serde_json::to_vec(&proof).unwrap().len() <= before + 6);
        proof.member_revision = 0;
        assert_eq!(proof.validate(), Err(FileError::StorageIntegrity));
    }
}
