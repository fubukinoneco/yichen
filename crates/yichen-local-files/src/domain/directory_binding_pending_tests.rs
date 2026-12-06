// Expected ACK rows use the original receipt, never the mutable current row.
use super::*;

fn pending_binding() -> DirectoryPublication {
    let part = BoundComponent { name: "Directory".encode_utf16().collect(), creation_time: Some(1),
        identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] } };
    let entry = BoundEntry { root_id: "root".into(), generation: 1, path: vec![part.clone()],
        snapshot: StoredSnapshot { identity: part.identity, directory: true, length: 0,
            creation_time: 1, last_write_time: 1, change_time: 1, attributes: 0x10 },
        directory_bindings: BTreeMap::new(), root_publication: None };
    DirectoryPublication { anchor_id: "a".repeat(64), root_id: "root".into(), root_generation: 1,
        physical_key: physical_key(&part).unwrap(), directory: true,
        binding_json: serde_json::to_value(DirectoryIdentity { version: 1, identity: part.identity, creation_time: 1 }).unwrap(),
        location_revision: 1, permission_path_key: Some(path_key(&entry.path).unwrap()),
        location_json: serde_json::to_value(DirectoryLocation { version: 1, entry, display_name: "Directory".into(), registered_sequence: None }).unwrap(),
        state: "active".into(), published: false, publication_epoch: 0, sharing_stopped: false, sharing_revision: 1,
        pending_catalog_actor: Some("b".repeat(64)), pending_catalog_operation: Some("binding.original".into()),
        permission_binding_version: 1, permission_retired_at: None }
}

#[test]
fn pending_binding_expected_committed_location_uses_exact_original_receipt_sequence() {
    let original = pending_binding();
    let effect = LocalFileEffectReceipt { operation_id: "binding.original".into(), state: LocalFileEffectState::Applied,
        accepted_sequence: Some(71), failure: None, entry: None, recycle_id: None };
    let original_before = serde_json::to_value(&original).unwrap(); let effect_before = effect.clone();
    let expected = registered_binding(&original, effect.accepted_sequence).unwrap();
    assert_eq!(registered_sequence(&expected), Ok(71));
    assert_ne!(expected, original, "pre-admission intent cannot be compared directly to the committed row");
    assert_eq!(expected, registered_binding(&original, Some(71)).unwrap());
    let arbitrary_current = registered_binding(&original, Some(72)).unwrap();
    assert_ne!(expected, arbitrary_current, "a convenient current-row sequence is not the original receipt sequence");
    let mut newer_loc = expected.clone(); newer_loc.location_revision = 2;
    assert_ne!(expected, newer_loc, "even equal sequence cannot acknowledge a different current loc");
    assert!(matches!(registered_binding(&original, None), Err(FileError::StorageIntegrity)));
    assert!(matches!(registered_binding(&original, Some(0)), Err(FileError::StorageIntegrity)));
    assert!(matches!(registered_binding(&expected, Some(72)), Err(FileError::StorageIntegrity)));
    assert_eq!(serde_json::to_value(&original).unwrap(), original_before);
    assert_eq!(effect, effect_before, "neither expected-row reconstruction nor availability rewrites the original effect");
}
