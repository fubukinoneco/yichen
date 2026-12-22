use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory_publication::DirectoryPublication;
    use serde_json::{Value, json};

    // V1 row invariants only. Live renames and moves use the V2 set-based plan.
    struct LocationChange {
        original: Value,
        next_location: Value,
        next_revision: i64,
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
}
