use super::*;

fn source() -> BoundEntry {
    BoundEntry { root_id: "root".into(), generation: 1, path: vec![], snapshot: StoredSnapshot {
        identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [1; 16] }, directory: true,
        creation_time: 3, length: 0, last_write_time: 4, change_time: 4, attributes: 0x10 },
        directory_bindings: BTreeMap::new(), root_publication: None }
}
fn intent(state: LocalFileEffectState) -> StoredIntent {
    StoredIntent { actor_binding: "a".repeat(64), operation_id: "purge.original".into(), request_digest: "b".repeat(64),
        payload: json!({"kind":"directory_recycle_purge","source":source()}), state, accepted_sequence: Some(7),
        receipt: Some(LocalFileEffectReceipt { operation_id: "purge.original".into(), state, accepted_sequence: Some(7),
            failure: if state == LocalFileEffectState::Rejected { Some(LocalFileEffectFailure::Unavailable) } else { None },
            entry: None, recycle_id: None }) }
}

#[test]
fn applied_partial_and_cancelled_are_terminal_not_generic_applied_completion() {
    let original = intent(LocalFileEffectState::Applied);
    let mut snapshot = source().snapshot; snapshot.change_time = 6;
    let progress = LocalFileRecyclePurgeProgress { manifested: 8, removed: 3, inventory_complete: true };
    let evidence = json!({"remaining_root":snapshot});
    let partial = LocalFileRecyclePurgeOutcome::Partial { removed: 3, manifested: 8,
        reason: LocalFileRecyclePurgeReason::NotEmpty, remaining_revision: object_revision(snapshot) };
    assert!(validate_projection(&original, &progress, Some(&partial), Some(&evidence)).is_ok());
    let cancelled = LocalFileRecyclePurgeOutcome::Cancelled { removed: 3, manifested: 8,
        remaining_revision: object_revision(snapshot) };
    assert!(validate_projection(&original, &progress, Some(&cancelled), Some(&evidence)).is_ok());
    assert_eq!(validate_projection(&original, &progress, None, Some(&evidence)), Err(FileError::StorageIntegrity));
    assert_eq!(validate_projection(&original, &progress, Some(&LocalFileRecyclePurgeOutcome::Completed {
        removed: 3, quarantined_metadata: 0 }), Some(&evidence)), Err(FileError::StorageIntegrity));
    let mut other_entity = evidence.clone(); other_entity["remaining_root"]["creation_time"] = json!(9);
    assert!(validate_projection(&original, &progress, Some(&partial), Some(&other_entity)).is_err());
    let mut mismatch = original.clone(); mismatch.receipt.as_mut().unwrap().accepted_sequence = Some(8);
    assert!(validate_projection(&mismatch, &progress, Some(&partial), Some(&evidence)).is_err());
}

#[test]
fn unknown_projection_preserves_original_operation_and_never_claims_complete() {
    let original = intent(LocalFileEffectState::ReconcileRequired);
    let progress = LocalFileRecyclePurgeProgress { manifested: 4, removed: 3, inventory_complete: true };
    assert!(validate_projection(&original, &progress, Some(&LocalFileRecyclePurgeOutcome::ReconcileRequired), None).is_ok());
    assert_eq!(original.operation_id, "purge.original");
    assert_eq!(original.accepted_sequence, Some(7));
    assert!(validate_projection(&original, &progress, Some(&LocalFileRecyclePurgeOutcome::Completed {
        removed: 4, quarantined_metadata: 0 }), Some(&json!({"remaining_root":null}))).is_err());
}

#[test]
fn inventory_cancellation_requires_fresh_same_entity_metadata_version() {
    let original = intent(LocalFileEffectState::Rejected);
    let progress = LocalFileRecyclePurgeProgress { manifested: 2, removed: 0, inventory_complete: false };
    let mut snapshot = source().snapshot; snapshot.change_time = 20;
    let outcome = LocalFileRecyclePurgeOutcome::Cancelled { removed: 0, manifested: 2,
        remaining_revision: object_revision(snapshot) };
    assert!(validate_projection(&original, &progress, Some(&outcome), Some(&json!({"remaining_root":snapshot}))).is_ok());
    assert!(validate_projection(&original, &progress, Some(&outcome), Some(&json!({"remaining_root":source().snapshot}))).is_err());
    assert!(validate_projection(&original, &progress, Some(&outcome), None).is_err());
}

#[test]
fn durable_cancel_projection_is_typed_and_revision_tracks_the_same_original_receipt() {
    assert_eq!(cancellation_requested(None), Ok(false));
    assert_eq!(cancellation_requested(Some(&json!({"purge_cancel_requested":true}))), Ok(true));
    assert_eq!(cancellation_requested(Some(&json!({"purge_cancel_requested":"true"}))), Err(FileError::StorageIntegrity));
    let mut receipt = LocalFileRecyclePurgeReceipt { effect: intent(LocalFileEffectState::EffectStarted).receipt.unwrap(),
        progress: LocalFileRecyclePurgeProgress { manifested: 3, removed: 1, inventory_complete: true }, outcome: None,
        cancellation_requested: false };
    let original = receipt.revision().unwrap(); assert_eq!(original, receipt.clone().revision().unwrap());
    receipt.cancellation_requested = true; assert_ne!(original, receipt.revision().unwrap());
    assert_eq!(receipt.effect.operation_id, "purge.original"); assert_eq!(receipt.effect.accepted_sequence, Some(7));
}
