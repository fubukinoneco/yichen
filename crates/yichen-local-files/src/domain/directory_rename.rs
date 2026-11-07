use super::*;
use crate::directory_publication::DirectoryPublication;
use crate::storage::db;
use serde_json::{Value, json};

const LOCATION_LIMIT: usize = 256;
const MANIFEST_BYTE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
struct LocationChange {
    original: Value,
    next_location: Value,
    next_revision: i64,
}
#[derive(Serialize, Deserialize)]
struct RenameLocations {
    version: u16,
    source: BoundEntry,
    new_name: String,
    changes: Vec<LocationChange>,
}

fn location_change(row: Value, source: &BoundEntry, new_name: &str)
    -> Result<LocationChange, FileError> {
    let directory = row["directory"].as_bool().ok_or(FileError::StorageIntegrity)?;
    if row["state"] != "active" || !row["pending_catalog_actor"].is_null()
        || !row["pending_catalog_operation"].is_null() { return Err(FileError::Conflict); }
    let mut next_location = row["location_json"].clone();
    let mut entry: BoundEntry = serde_json::from_value(if directory {
        next_location["entry"].clone()
    } else { next_location.clone() }).map_err(|_| FileError::StorageIntegrity)?;
    if directory {
        let publication: DirectoryPublication = serde_json::from_value(row.clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        publications::location(&publication)?;
    } else if row["binding_json"]["identity"] != json!(entry.snapshot.identity)
        || row["binding_json"]["creation_time"] != json!(entry.snapshot.creation_time) {
        return Err(FileError::StorageIntegrity);
    }
    if entry.root_id != source.root_id || entry.generation != source.generation
        || !entry.path.starts_with(&source.path) || source.path.is_empty()
    { return Err(FileError::StorageIntegrity); }
    let leaf = entry.path.last().ok_or(FileError::StorageIntegrity)?;
    if row["physical_key"].as_str() != publications::physical_key(leaf).as_deref()
        || entry.snapshot.identity != leaf.identity
        || Some(entry.snapshot.creation_time) != leaf.creation_time
    { return Err(FileError::StorageIntegrity); }
    entry.path[source.path.len() - 1].name = new_name.encode_utf16().collect();
    entry.directory_bindings.clear(); entry.root_publication = None;
    if directory { next_location["entry"] = serde_json::to_value(entry).map_err(|_| FileError::StorageIntegrity)?; }
    else { next_location = serde_json::to_value(entry).map_err(|_| FileError::StorageIntegrity)?; }
    let next_revision = row["location_revision"].as_i64().filter(|value| *value > 0)
        .and_then(|value| value.checked_add(1)).ok_or(FileError::LimitExceeded)?;
    Ok(LocationChange { original: row, next_location, next_revision })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(id: u8, path: Vec<BoundComponent>, directory: bool) -> BoundEntry {
        let identity = StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] };
        BoundEntry { root_id: "root".into(), generation: 1, path,
            snapshot: StoredSnapshot { identity, directory, creation_time: i64::from(id),
                length: 0, last_write_time: 1, change_time: 1, attributes: if directory { 0x10 } else { 0x20 } },
            directory_bindings: BTreeMap::new(), root_publication: None }
    }
    fn component(name: &str, id: u8) -> BoundComponent {
        BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
            identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
    }
    fn row(entry: BoundEntry) -> Value {
        let key = publications::physical_key(entry.path.last().unwrap()).unwrap();
        let directory = entry.snapshot.directory;
        let identity = entry.snapshot.identity; let birth = entry.snapshot.creation_time;
        json!({"anchor_id":"a".repeat(64),"root_id":"root","root_generation":1,
            "physical_key":key,"directory":directory,"location_revision":3,"state":"active",
            "binding_json":{"version":1,"identity":identity,"creation_time":birth},
            "location_json": if directory { json!({"version":1,"entry":entry,"display_name":"Public alias"}) } else { json!(entry) },
            "published":directory,"publication_epoch":2,"sharing_stopped":false,"sharing_revision":4,
            "pending_catalog_actor":null,"pending_catalog_operation":null})
    }
    #[test]
    fn same_parent_locations_keep_identity_rules_and_exact_ancestry() {
        let source = entry(2, vec![component("before", 2)], true);
        for (directory, id) in [(true, 3), (false, 4)] {
            let original = row(entry(id, vec![component("before", 2), component("child", id)], directory));
            let changed = location_change(original.clone(), &source, "after").unwrap();
            assert_eq!(changed.original, original);
            assert_eq!(changed.next_revision, 4);
            let located = if directory { &changed.next_location["entry"] } else { &changed.next_location };
            assert_eq!(located["path"][0]["name"], json!("after".encode_utf16().collect::<Vec<_>>()));
            assert_eq!(located["path"][1], json!(component("child", id)));
            if directory { assert_eq!(changed.next_location["display_name"], "Public alias"); }
        }
        let other = row(entry(3, vec![component("other", 2), component("child", 3)], true));
        assert!(matches!(location_change(other, &source, "after"), Err(FileError::StorageIntegrity)));
        let mut pending = row(source.clone()); pending["pending_catalog_actor"] = json!("b".repeat(64));
        assert!(matches!(location_change(pending, &source, "after"), Err(FileError::Conflict)));
    }
    #[test]
    fn stale_or_unconfirmed_location_never_becomes_an_active_rename_plan() {
        let source = entry(2, vec![component("before", 2)], true);
        for state in ["moving", "quarantined"] {
            let mut value = row(source.clone()); value["state"] = json!(state);
            assert!(matches!(location_change(value, &source, "after"), Err(FileError::Conflict)));
        }
        let mut value = row(source.clone()); value["binding_json"]["creation_time"] = json!(9);
        assert!(matches!(location_change(value, &source, "after"), Err(FileError::StorageIntegrity)));
        let mut value = row(source.clone()); value["location_revision"] = json!(i64::MAX);
        assert!(matches!(location_change(value, &source, "after"), Err(FileError::LimitExceeded)));
    }
}

impl LocalFileManager {
    pub(super) fn refuse_private_directory_ancestor(&self, source: &BoundEntry) -> Result<(), FileError> {
        let identity = source.snapshot.identity;
        let birth = source.snapshot.creation_time;
        let roots = self.store.roots()?;
        for reservation in self.store.private_control_reservations()? {
            if reservation.parent.identity == identity && reservation.parent.creation_time == birth
                || matches!(&reservation.location, PrivateControlLocation::NativeOwnerSelectedParent(proof)
                    if proof.continuity.directories.iter().any(|part|
                        part.identity == identity && part.creation_time == birth))
                || matches!(&reservation.location, PrivateControlLocation::BoundRoot { root_id, .. }
                    if roots.iter().filter(|root| &root.root_id == root_id).any(|root|
                        root.continuity.as_ref().is_some_and(|proof| proof.directories.iter().any(|part|
                            part.identity == identity && part.creation_time == birth))))
            { return Err(FileError::Conflict); }
        }
        Ok(())
    }

    pub(super) fn effect_directory_rename(&self, actor: &TrustedFileActor, tx: &mut Transaction<'_>,
        prepared: &PreparedMutation, root: &RootBinding, parent: &NativeDirectory, now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        let source = prepared.source.as_ref().ok_or(FileError::StorageIntegrity)?;
        if !actor.is_local_owner() || prepared.action != ServerFileAction::MoveRename
            || !source.snapshot.directory || source.path.is_empty()
            || source.path[..source.path.len() - 1] != prepared.parent.path
        { return Err(FileError::Unavailable); }
        self.refuse_private_directory_ancestor(source)?;
        let original_name = source.path.last().ok_or(FileError::Denied)?;
        Self::assert_public_name(&self.private_exclusions()?, parent.snapshot()?.into(), &original_name.name)?;
        Self::assert_public_entity(&self.private_exclusions()?, &source.snapshot)?;
        let new_name = prepared.name.as_deref().ok_or(FileError::StorageIntegrity)?;
        let plan = self.store.start_directory_rename(&prepared.intent, root, source, new_name)?;
        let actual = parent.rename_child_directory(&OsString::from_wide(&original_name.name),
            source.snapshot.into(), new_name);
        let snapshot = match actual {
            Ok(snapshot) => StoredSnapshot::from(snapshot),
            Err(error) => {
                let Some(refusal) = native_refusal(error) else { return Err(FileError::EffectUncertain); };
                PostgresLocalFileStore::finish_directory_rename(tx, &prepared.intent, &plan, None)?;
                let receipt = LocalFileEffectReceipt { operation_id: prepared.intent.operation_id.clone(),
                    state: LocalFileEffectState::Rejected, accepted_sequence: prepared.intent.accepted_sequence,
                    failure: Some(crate::storage::error_failure(refusal)), entry: None, recycle_id: None };
                PostgresLocalFileStore::finish(tx, &prepared.intent, &receipt,
                    &json!({"directory_rename":plan,"native_refusal":format!("{error:?}")}))?;
                // Returning Ok commits restored metadata plus the true refusal
                // receipt together; the public replay contract remains Err.
                return Ok(receipt);
            }
        };
        for change in &plan.changes {
            if change.original["directory"] == json!(true) && change.original["permission_binding_version"] == json!(1) {
                let binding: DirectoryPublication = serde_json::from_value(change.original.clone())
                    .map_err(|_| FileError::StorageIntegrity)?;
                self.record_permission_invalidation(actor, &binding, directory_binding::DirectoryPermissionObservation {
                    through_sequence: prepared.intent.accepted_sequence.ok_or(FileError::StorageIntegrity)?
                        .checked_sub(1).ok_or(FileError::StorageIntegrity)?,
                })?;
            }
        }
        PostgresLocalFileStore::finish_directory_rename(tx, &prepared.intent, &plan, Some(snapshot))?;
        let mut entry = source.clone();
        entry.path.last_mut().ok_or(FileError::StorageIntegrity)?.name = new_name.encode_utf16().collect();
        entry.snapshot = snapshot;
        // Like the original mutation receipt, this is the effect's result ref,
        // not a fresh action projection or a nested authorization transaction.
        let entry = self.issue_view(actor, entry, new_name.into(), vec![], now)?;
        let receipt = LocalFileEffectReceipt { operation_id: prepared.intent.operation_id.clone(),
            state: LocalFileEffectState::Applied, accepted_sequence: prepared.intent.accepted_sequence,
            failure: None, entry: Some(entry), recycle_id: None };
        PostgresLocalFileStore::finish(tx, &prepared.intent, &receipt,
            &json!({"directory_rename":plan,"actual":snapshot}))?;
        Ok(receipt)
    }
}

impl PostgresLocalFileStore {
    fn start_directory_rename(&self, intent: &StoredIntent, root: &RootBinding,
        source: &BoundEntry, new_name: &str) -> Result<RenameLocations, FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let generation = i64::try_from(root.security_generation).map_err(|_| FileError::StorageIntegrity)?;
        let prefix = serde_json::to_value(&source.path).map_err(|_| FileError::StorageIntegrity)?;
        let depth = i64::try_from(source.path.len()).map_err(|_| FileError::LimitExceeded)?;
        let rows = tx.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE root_id=$1 AND root_generation=$2 AND state IN ('active','moving','quarantined') AND (SELECT jsonb_agg(value ORDER BY ordinal) FROM jsonb_array_elements(CASE WHEN a.directory THEN a.location_json#>'{entry,path}' ELSE a.location_json->'path' END) WITH ORDINALITY parts(value,ordinal) WHERE ordinal<=$3)=$4 ORDER BY anchor_id LIMIT 257 FOR UPDATE OF a",
            &[&root.root_id, &generation, &depth, &prefix]).map_err(db)?;
        if rows.len() > LOCATION_LIMIT { return Err(FileError::LimitExceeded); }
        let key = publications::physical_key(source.path.last().ok_or(FileError::Denied)?)
            .ok_or(FileError::Unavailable)?;
        let mut rows: Vec<Value> = rows.into_iter().map(|row| row.get(0)).collect();
        if !rows.iter().any(|row| row["physical_key"].as_str() == Some(key.as_str())) {
            if rows.len() == LOCATION_LIMIT { return Err(FileError::LimitExceeded); }
            let publication = DirectoryPublication { anchor_id: token()?, root_id: root.root_id.clone(),
                root_generation: root.security_generation, physical_key: key,
                binding_json: json!({"version":1,"identity":source.snapshot.identity,"creation_time":source.snapshot.creation_time}),
                directory: true, location_revision: 1,
                location_json: serde_json::to_value(publications::DirectoryLocation { version: 1, entry: source.clone(),
                    display_name: "Directory".into(), registered_sequence: None }).map_err(|_| FileError::StorageIntegrity)?,
                state: "active".into(), published: false, publication_epoch: 0, sharing_stopped: false,
                sharing_revision: 1, pending_catalog_actor: None, pending_catalog_operation: None,
                permission_binding_version: 0, permission_path_key: None, permission_retired_at: None };
            Self::register_directory(&mut tx, &publication)?;
            rows.push(tx.query_one("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE anchor_id=$1",
                &[&publication.anchor_id]).map_err(db)?.get(0));
        }
        let plan = RenameLocations { version: 1, source: source.clone(), new_name: new_name.into(),
            changes: rows.into_iter().map(|row| location_change(row, source, new_name)).collect::<Result<_, _>>()? };
        let manifest = serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?;
        let bytes = serde_json::to_vec(&manifest).map_err(|_| FileError::StorageIntegrity)?;
        if bytes.len() > MANIFEST_BYTE_LIMIT { return Err(FileError::LimitExceeded); }
        let digest = hex(&Sha256::digest(bytes));
        tx.execute("INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'committing')",
            &[&intent.actor_binding, &intent.operation_id, &digest, &manifest]).map_err(db)?;
        for change in &plan.changes {
            if tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='moving' WHERE anchor_id=$1 AND to_jsonb(a)=$2",
                &[&change.original["anchor_id"].as_str().ok_or(FileError::StorageIntegrity)?, &change.original]).map_err(db)? != 1
            { return Err(FileError::Conflict); }
        }
        // Moving bindings and the original started intent become durable
        // together before the sole native dispatch. Unknown ACK never retries.
        if tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared'",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &manifest]).map_err(db)? != 1
        { return Err(FileError::EffectUncertain); }
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(plan)
    }

    fn finish_directory_rename(tx: &mut Transaction<'_>, intent: &StoredIntent,
        plan: &RenameLocations, actual: Option<StoredSnapshot>) -> Result<(), FileError> {
        for change in &plan.changes {
            let mut expected = change.original.clone(); expected["state"] = json!("moving");
            let mut location = if actual.is_some() { change.next_location.clone() } else { change.original["location_json"].clone() };
            let revision = if actual.is_some() { change.next_revision } else {
                change.original["location_revision"].as_i64().ok_or(FileError::StorageIntegrity)? };
            if let Some(snapshot) = actual {
                if location["entry"]["path"].as_array().is_some_and(|path| path.len() == plan.source.path.len()) {
                    location["entry"]["snapshot"] = serde_json::to_value(snapshot).map_err(|_| FileError::StorageIntegrity)?;
                }
            }
            let retired = if actual.is_some() && change.original["permission_binding_version"] == json!(1) {
                Some(i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default().as_millis()).map_err(|_| FileError::StorageIntegrity)?)
            } else { change.original["permission_retired_at"].as_i64() };
            let permission_path_key = if change.original["permission_binding_version"] == json!(1) {
                let entry: BoundEntry = serde_json::from_value(location["entry"].clone()).map_err(|_| FileError::StorageIntegrity)?;
                Some(directory_binding::path_key(&entry.path)?)
            } else { change.original["permission_path_key"].as_str().map(str::to_owned) };
            if tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='active',location_revision=$2,location_json=$3,permission_path_key=$5,permission_retired_at=$6 WHERE anchor_id=$1 AND to_jsonb(a)=$4",
                &[&change.original["anchor_id"].as_str().ok_or(FileError::StorageIntegrity)?, &revision, &location, &expected,
                    &permission_path_key, &retired]).map_err(db)? != 1
            { return Err(FileError::EffectUncertain); }
        }
        // The original Rejected receipt is terminal on a known native refusal;
        // ready records a restored plan, never permission to dispatch it again.
        let phase = if actual.is_some() { "applied" } else { "ready" };
        if tx.execute("UPDATE yichen_local_files.directory_effects SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2 AND phase='committing'",
            &[&intent.actor_binding, &intent.operation_id, &phase]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        Ok(())
    }
}
