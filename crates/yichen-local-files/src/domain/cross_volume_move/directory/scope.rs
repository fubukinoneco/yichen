//! Current Move scope is a request-local proof, never historical plan authority.
use super::*;
use crate::directory_publication::DirectoryPublication;
use crate::storage::db;
use postgres::GenericClient;

const PAGE: i64 = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectoryMoveScopeProof {
    member_revision: u64,
    policy_key_digest: String,
    metadata_digest: String,
    metadata_count: i64,
    bindings_digest: String,
    qualified_directory_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct TreeCurrent {
    pub(super) checks: Vec<(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)>,
    scope: Option<DirectoryMoveScopeProof>,
}

pub(super) struct QualifiedScope {
    pub(super) current: TreeCurrent,
    routes: Vec<BoundEntry>,
}

fn digest(value: &impl Serialize) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(value)
        .map_err(|_| FileError::StorageIntegrity)?)))
}

fn registered_page<C: GenericClient>(client: &mut C, source: &BoundEntry, after: &str)
    -> Result<Vec<Value>, FileError> {
    let generation = i64::try_from(source.generation).map_err(|_| FileError::StorageIntegrity)?;
    let key = publications::physical_key(source.path.last().ok_or(FileError::Denied)?)
        .ok_or(FileError::Unavailable)?;
    let identity = json!(source.snapshot.identity);
    let birth = json!(source.snapshot.creation_time);
    client.query(
        "SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a \
         WHERE a.root_id=$1 AND a.root_generation=$2 \
         AND a.state IN ('active','moving','quarantined') \
         AND (a.physical_key=$3 OR EXISTS(SELECT 1 FROM jsonb_array_elements(\
             CASE WHEN a.directory THEN a.location_json#>'{entry,path}' ELSE a.location_json->'path' END\
         ) p WHERE p->'identity'=$4 AND p->'creation_time'=$5)) \
         AND a.anchor_id>$6 ORDER BY a.anchor_id LIMIT $7",
        &[&source.root_id, &generation, &key, &identity, &birth, &after, &PAGE],
    ).map_err(db)?.into_iter().map(|row| Ok(row.get(0))).collect()
}

fn visit_registered_pages(
    mut page: impl FnMut(&str) -> Result<Vec<Value>, FileError>,
    mut visit: impl FnMut(Value) -> Result<(), FileError>,
) -> Result<(String, i64), FileError> {
    let mut after = String::new();
    let mut count = 0i64;
    let mut hash = Sha256::new();
    loop {
        let rows = page(&after)?;
        if rows.is_empty() { break; }
        for value in rows {
            let anchor = value["anchor_id"].as_str()
                .filter(|anchor| anchor.len() == 64 && anchor.bytes().all(|byte|
                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
                .ok_or(FileError::StorageIntegrity)?;
            if anchor <= after.as_str() { return Err(FileError::StorageIntegrity); }
            after = anchor.to_owned();
            let bytes = serde_json::to_vec(&value).map_err(|_| FileError::StorageIntegrity)?;
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
            count = count.checked_add(1).ok_or(FileError::StorageIntegrity)?;
            visit(value)?;
        }
    }
    Ok((hex(&hash.finalize()), count))
}

fn current_relative_entry(value: &Value, source: &BoundEntry) -> Result<BoundEntry, FileError> {
    // No accepted foreign effect or unknown pending catalog update becomes an
    // authorization fact. Our source retirement is checked only before its
    // native effect; subsequent preservation uses its original receipt instead.
    if value["state"] != "active" || !value["pending_catalog_actor"].is_null()
        || !value["pending_catalog_operation"].is_null()
    {
        return Err(FileError::Unavailable);
    }
    let directory = value["directory"].as_bool().ok_or(FileError::StorageIntegrity)?;
    let mut entry: BoundEntry = if directory {
        let publication: DirectoryPublication = serde_json::from_value(value.clone())
            .map_err(|_| FileError::StorageIntegrity)?;
        publication.validate()?;
        publications::location(&publication)?.entry
    } else {
        serde_json::from_value(value["location_json"].clone())
            .map_err(|_| FileError::StorageIntegrity)?
    };
    let leaf = entry.path.last().ok_or(FileError::StorageIntegrity)?;
    if entry.root_id != source.root_id || entry.generation != source.generation
        || entry.snapshot.directory != directory || entry.snapshot.creation_time <= 0
        || entry.path.iter().any(|part| part.creation_time.is_none_or(|birth| birth <= 0))
        || leaf.identity != entry.snapshot.identity
        || leaf.creation_time != Some(entry.snapshot.creation_time)
        || value["physical_key"].as_str() != publications::physical_key(leaf).as_deref()
        || value["binding_json"]["identity"] != json!(entry.snapshot.identity)
        || value["binding_json"]["creation_time"] != entry.snapshot.creation_time
    {
        return Err(FileError::StorageIntegrity);
    }
    let mut positions = entry.path.iter().enumerate().filter(|(_, part)|
        part.identity == source.snapshot.identity
            && part.creation_time == Some(source.snapshot.creation_time));
    let offset = positions.next().map(|(offset, _)| offset).ok_or(FileError::StorageIntegrity)?;
    if positions.next().is_some() { return Err(FileError::StorageIntegrity); }
    let path: Vec<_> = source.path.iter().chain(entry.path[offset + 1..].iter()).cloned().collect();
    if directory && value["permission_binding_version"] == 1
        && value["permission_retired_at"].is_null() && path != entry.path
    {
        return Err(FileError::StaleReference);
    }
    entry.path = path;
    entry.directory_bindings.clear();
    entry.root_publication = None;
    Ok(entry)
}

fn inherited_endpoints(
    snapshot: &dyn LocalFileActionSnapshot,
    source: FileAuthorizationTarget,
    parent: FileAuthorizationTarget,
) -> Result<Vec<(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)>, FileError> {
    let stamp = snapshot.authorize_directory_move_inheritance(&source)?;
    if stamp.member_revision == 0 || snapshot.revision_key().is_empty() {
        return Err(FileError::Unavailable);
    }
    if snapshot.authorize(&parent, ServerFileAction::MoveRename)? != stamp {
        return Err(FileError::Conflict);
    }
    Ok(vec![(source, ServerFileAction::MoveRename, stamp),
        (parent, ServerFileAction::MoveRename, stamp)])
}

fn directory_route(mut entry: BoundEntry) -> Result<BoundEntry, FileError> {
    if !entry.snapshot.directory {
        entry.path.pop().ok_or(FileError::StorageIntegrity)?;
        let parent = entry.path.last().ok_or(FileError::StorageIntegrity)?;
        // A route marker carries only the already-bound directory identity and
        // birth. It is never a native full-snapshot observation or effect CAS.
        entry.snapshot = StoredSnapshot {
            identity: parent.identity,
            creation_time: parent.creation_time.ok_or(FileError::StorageIntegrity)?,
            directory: true, length: 0, last_write_time: 0, change_time: 0, attributes: 0x10,
        };
    }
    Ok(entry)
}

impl QualifiedScope {
    pub(super) fn prove_registered_routes(&self, manager: &LocalFileManager,
        actor: &TrustedFileActor, root: &RootBinding) -> Result<(), FileError> {
        // All policy/metadata decisions completed before this first native IO.
        for entry in &self.routes {
            let directory = manager.open_directory_after_binding_batch(actor, root, entry)?;
            let actual: StoredSnapshot = directory.snapshot()?.into();
            let leaf = entry.path.last().ok_or(FileError::StorageIntegrity)?;
            if actual.identity != leaf.identity || Some(actual.creation_time) != leaf.creation_time {
                return Err(FileError::StaleReference);
            }
        }
        Ok(())
    }
}

impl LocalFileManager {
    pub(super) fn qualify_directory_move_scope(&self, actor: &TrustedFileActor,
        source_root: &RootBinding, source: &BoundEntry, destination_root: &RootBinding,
        parent: &BoundEntry, operation: &str, snapshot: &dyn LocalFileActionSnapshot)
        -> Result<QualifiedScope, FileError> {
        if actor.is_local_owner() || !source.snapshot.directory || source.path.is_empty()
            || source_root.source_kind != crate::RootSourceKind::MappedDrive
            || destination_root.source_kind != crate::RootSourceKind::MappedDrive
        {
            return Err(FileError::Denied);
        }
        let checks = inherited_endpoints(snapshot, self.target(source_root, source),
            self.target(destination_root, parent))?;
        self.check_directory_bindings(actor, source)?;
        self.check_directory_bindings(actor, parent)?;
        self.refuse_private_directory_ancestor(source)?;
        let stamp = checks[0].2;
        let exclusions = self.private_exclusions_for_move(&actor.task_owner(), operation)?;
        let mut routes = BTreeMap::<String, BoundEntry>::new();
        let mut qualify = |entry: BoundEntry| -> Result<(), FileError> {
            Self::assert_public_entity(&exclusions, &entry.snapshot)?;
            let mut entry = directory_route(entry)?;
            Self::assert_public_entity(&exclusions, &entry.snapshot)?;
            self.refuse_private_directory_ancestor(&entry)?;
            let key = digest(&entry.path)?;
            if let Some(previous) = routes.get(&key) {
                if previous.path != entry.path { return Err(FileError::StorageIntegrity); }
                return Ok(());
            }
            let facts = self.current_permission_facts(actor, source_root, &[&entry])?;
            entry.directory_bindings = publications::bindings(&entry, &facts, true)?;
            if snapshot.authorize(&self.target(source_root, &entry), ServerFileAction::MoveRename)? != stamp {
                return Err(FileError::Conflict);
            }
            routes.insert(key, entry);
            Ok(())
        };
        qualify(source.clone())?;
        let (metadata_digest, metadata_count) = visit_registered_pages(|after| {
            let mut client = self.store.client()?;
            registered_page(&mut *client, source, after)
        }, |value| qualify(current_relative_entry(&value, source)?))?;
        let routes: Vec<_> = routes.into_values().collect();
        let proof = DirectoryMoveScopeProof {
            member_revision: stamp.member_revision,
            policy_key_digest: hex(&Sha256::digest(snapshot.revision_key().as_bytes())),
            metadata_digest, metadata_count,
            bindings_digest: digest(&(source_root, source, destination_root, parent, &routes))?,
            qualified_directory_count: routes.len(),
        };
        Ok(QualifiedScope { current: TreeCurrent { checks, scope: Some(proof) }, routes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Mutex;

    struct Snapshot {
        inherited: bool,
        denied: BTreeSet<String>,
        actions: Mutex<Vec<ServerFileAction>>,
    }
    impl LocalFileActionSnapshot for Snapshot {
        fn revision_key(&self) -> &str { "member-and-catalog:7" }
        fn authorize(&self, target: &FileAuthorizationTarget, action: ServerFileAction)
            -> Result<FileAuthorizationStamp, FileError> {
            self.actions.lock().unwrap().push(action);
            if action != ServerFileAction::MoveRename || self.denied.contains(&target.directory_anchor) {
                return Err(FileError::Denied);
            }
            Ok(FileAuthorizationStamp { member_revision: 7 })
        }
        fn authorize_directory_move_inheritance(&self, target: &FileAuthorizationTarget)
            -> Result<FileAuthorizationStamp, FileError> {
            if !self.inherited { return Err(FileError::Denied); }
            self.authorize(target, ServerFileAction::MoveRename)
        }
    }

    fn descendant(source: &BoundEntry, number: u64, directory: bool) -> BoundEntry {
        let mut entry = source.clone();
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&number.to_le_bytes());
        entry.snapshot.identity = StoredIdentity::WindowsFileId128 { volume: 7, file_id };
        entry.snapshot.creation_time = 20;
        entry.snapshot.directory = directory;
        entry.path.push(BoundComponent { name: format!("child-{number}").encode_utf16().collect(),
            identity: entry.snapshot.identity, creation_time: Some(20) });
        entry.directory_bindings.clear();
        entry
    }

    fn row(entry: &BoundEntry, number: u64, retired: bool) -> Value {
        json!({"anchor_id":format!("{number:064x}"),"root_id":entry.root_id,
            "root_generation":entry.generation,
            "physical_key":publications::physical_key(entry.path.last().unwrap()).unwrap(),
            "binding_json":{"version":1,"identity":entry.snapshot.identity,"creation_time":entry.snapshot.creation_time},
            "directory":entry.snapshot.directory,"location_revision":1,
            "permission_binding_version":if entry.snapshot.directory { 1 } else { 0 },
            "permission_path_key":if entry.snapshot.directory { Some(directory_binding::path_key(&entry.path).unwrap()) } else { None },
            "permission_retired_at":if retired { Some(30) } else { None },
            "location_json":if entry.snapshot.directory {
                json!({"version":1,"entry":entry,"display_name":"Synthetic","registered_sequence":1})
            } else { json!(entry) },
            "state":"active","published":false,"publication_epoch":0,"sharing_stopped":false,
            "sharing_revision":1,"pending_catalog_actor":null,"pending_catalog_operation":null})
    }

    fn pages(rows: &[Value], after: &str) -> Vec<Value> {
        rows.iter().filter(|row| row["anchor_id"].as_str().unwrap() > after)
            .take(PAGE as usize).cloned().collect()
    }

    #[test]
    fn registered_move_preflight_reaches_a_deny_after_the_first_page_before_any_native_boundary() {
        let plan = super::super::tests::plan();
        let rows: Vec<_> = (1..=513).map(|n| row(&descendant(&plan.source, n, true), n, false)).collect();
        let denied = descendant(&plan.source, 513, true);
        let denied = directory_binding::authorization_target(&plan.source_root, &denied).directory_anchor;
        let policy = Snapshot { inherited: true, denied: [denied].into(), actions: Mutex::new(Vec::new()) };
        let native_calls = Cell::new(0);
        let visited = Cell::new(0);
        let outcome = (|| -> Result<(), FileError> {
            let checks = inherited_endpoints(&policy,
                directory_binding::authorization_target(&plan.source_root, &plan.source),
                directory_binding::authorization_target(&plan.destination_root, &plan.parent))?;
            visit_registered_pages(|after| Ok(pages(&rows, after)), |value| {
                visited.set(visited.get() + 1);
                let entry = directory_route(current_relative_entry(&value, &plan.source)?)?;
                assert_eq!(policy.authorize(&directory_binding::authorization_target(&plan.source_root, &entry),
                    ServerFileAction::MoveRename)?, checks[0].2);
                Ok(())
            })?;
            native_calls.set(native_calls.get() + 1);
            Ok(())
        })();
        assert_eq!(outcome, Err(FileError::Denied));
        assert_eq!(visited.get(), 513);
        assert_eq!(native_calls.get(), 0);
        assert!(policy.actions.lock().unwrap().iter().all(|action| *action == ServerFileAction::MoveRename));
    }

    #[test]
    fn source_inheritance_and_supported_snapshot_are_required_before_registered_scope() {
        let plan = super::super::tests::plan();
        let source = directory_binding::authorization_target(&plan.source_root, &plan.source);
        let parent = directory_binding::authorization_target(&plan.destination_root, &plan.parent);
        let policy = Snapshot { inherited: false, denied: BTreeSet::new(), actions: Mutex::new(Vec::new()) };
        assert_eq!(inherited_endpoints(&policy, source.clone(), parent.clone()), Err(FileError::Denied));
        assert!(policy.actions.lock().unwrap().is_empty());
        struct HistoricalSnapshot;
        impl LocalFileActionSnapshot for HistoricalSnapshot {
            fn revision_key(&self) -> &str { "historical-endpoints-only" }
            fn authorize(&self, _: &FileAuthorizationTarget, action: ServerFileAction)
                -> Result<FileAuthorizationStamp, FileError> {
                assert_eq!(action, ServerFileAction::MoveRename);
                Ok(FileAuthorizationStamp { member_revision: 7 })
            }
        }
        assert_eq!(inherited_endpoints(&HistoricalSnapshot, source.clone(), parent.clone()), Err(FileError::Unavailable),
            "an old adapter/plan is not authority to continue bytes with endpoint checks alone");
        let policy = Snapshot { inherited: true, denied: BTreeSet::new(), actions: Mutex::new(Vec::new()) };
        assert_eq!(inherited_endpoints(&policy, source, parent).unwrap().len(), 2);
    }

    #[test]
    fn registered_set_fingerprint_covers_new_rows_rebindings_and_pending_rows_fail_closed() {
        let plan = super::super::tests::plan();
        let child = descendant(&plan.source, 1, true);
        let first = row(&child, 1, false);
        let fingerprint = |rows: &[Value]| visit_registered_pages(|after| Ok(pages(rows, after)),
            |value| { current_relative_entry(&value, &plan.source)?; Ok(()) });
        let original = fingerprint(&[first.clone()]).unwrap();
        let mut changed = first.clone();
        changed["location_revision"] = json!(2);
        assert_ne!(fingerprint(&[changed.clone()]).unwrap(), original);
        assert_ne!(fingerprint(&[first.clone(), row(&descendant(&plan.source, 2, true), 2, false)]).unwrap(), original);
        for state in ["moving", "quarantined"] {
            changed = first.clone(); changed["state"] = json!(state);
            assert_eq!(fingerprint(&[changed]), Err(FileError::Unavailable));
        }
        for field in ["pending_catalog_actor", "pending_catalog_operation"] {
            changed = first.clone(); changed[field] = json!("another-operation");
            assert_eq!(fingerprint(&[changed]), Err(FileError::Unavailable));
        }
    }

    #[test]
    fn only_retired_metadata_can_reconstruct_a_route_and_registered_files_use_their_parent() {
        let plan = super::super::tests::plan();
        let mut old = descendant(&plan.source, 1, true);
        old.path[0].name = "old-source-name".encode_utf16().collect();
        assert_eq!(current_relative_entry(&row(&old, 1, false), &plan.source), Err(FileError::StaleReference));
        let current = current_relative_entry(&row(&old, 1, true), &plan.source).unwrap();
        assert!(current.path.starts_with(&plan.source.path));
        let file = descendant(&current, 2, false);
        let value = row(&file, 2, false);
        let directory = directory_route(current_relative_entry(&value, &plan.source).unwrap()).unwrap();
        assert_eq!(directory.path, current.path);
        assert_eq!(directory.snapshot.identity, current.snapshot.identity);
        assert_eq!(directory.snapshot.creation_time, current.snapshot.creation_time);
        assert!(directory.snapshot.directory);
        let mut unknown = value;
        unknown["location_json"]["path"][0]["creation_time"] = Value::Null;
        assert_eq!(current_relative_entry(&unknown, &plan.source), Err(FileError::StorageIntegrity));
    }

    #[test]
    fn transient_scope_does_not_change_historical_plan_descriptor_or_phase_receipts() {
        let original = super::super::tests::plan();
        let encoded = serde_json::to_value(&original).unwrap();
        let loaded: DirectoryMovePlan = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(loaded.digest().unwrap(), original.digest().unwrap());
        assert_eq!(loaded.descriptor, original.descriptor);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), encoded);
        assert!(encoded.get("scope").is_none());
        let proof = DirectoryMoveScopeProof { member_revision: 7, policy_key_digest: "a".repeat(64),
            metadata_digest: "b".repeat(64), metadata_count: 513, bindings_digest: "c".repeat(64),
            qualified_directory_count: 513 };
        for field in 0..6 {
            let mut changed = proof.clone();
            match field {
                0 => changed.member_revision += 1,
                1 => changed.policy_key_digest = "d".repeat(64),
                2 => changed.metadata_digest = "d".repeat(64),
                3 => changed.metadata_count += 1,
                4 => changed.bindings_digest = "d".repeat(64),
                _ => changed.qualified_directory_count += 1,
            }
            assert_ne!(changed, proof, "bounded IO must not consume a changed current proof");
        }
    }
}
