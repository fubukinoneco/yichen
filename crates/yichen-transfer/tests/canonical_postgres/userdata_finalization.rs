use super::*;
use yichen_transfer::{
    CanonicalTransferPreparation, CanonicalTransferPurpose, CanonicalTransferTask,
    ComponentUserDataBinding, ComponentUserDataFinalizationIntent,
    ComponentUserDataFinalizationPhase as Phase, UserDataFinalizationClaimOutcome as Claim,
};

fn completed_upload(store: &PostgresTransferStore, id: &str) -> CanonicalTransferTask {
    let (mut checkpoint, context, _) = binding(id, 0);
    let descriptor = &mut checkpoint.descriptor;
    descriptor.direction = TransferDirection::Upload;
    descriptor.chunk_bytes = 32_768;
    descriptor.source.domain = "component.user_data".into();
    descriptor.source.version = sha256(&[]);
    descriptor.sink.domain = "component.user_data".into();
    let purpose =
        CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(ComponentUserDataBinding {
            contract_version: 1,
            host_owner_person_id: "fixture-host-person".into(),
            host_personal_workspace_id: "fixture-host-personal-workspace".into(),
            member_id: "one-account".into(),
            component_id: "fixture.userdata".into(),
            originating_instance_id: "original-instance".into(),
            relative_path: "owned/data.bin".into(),
        });
    let request_sha = sha256(id.as_bytes());
    let identity = &checkpoint.descriptor.identity;
    store
        .claim_canonical_intake_with_purpose(identity, &context.actor, &request_sha, Some(&purpose))
        .unwrap();
    store
        .record_canonical_intake_preparation(
            identity,
            &context.actor,
            &request_sha,
            &purpose,
            &CanonicalTransferPreparation {
                descriptor: checkpoint.descriptor.clone(),
                staging_id: checkpoint.staging_id.clone(),
            },
        )
        .unwrap();
    let mut task = store
        .create_canonical_task_with_purpose(
            &checkpoint,
            &context,
            &request_sha,
            None,
            Some(&purpose),
            TaskVisibility::Shared,
            None,
            1,
        )
        .unwrap();
    for (state, now) in [
        (UnifiedTransferState::Admitted, 2),
        (UnifiedTransferState::Verifying, 3),
        (UnifiedTransferState::Committing, 4),
    ] {
        let mut progress = task.progress.clone();
        progress.state = state;
        if state == UnifiedTransferState::Verifying {
            progress.verified_sha256 = Some(sha256(&[]));
        }
        task = store
            .save_canonical_task(identity, &progress, task.revision, 0, None, None, now)
            .unwrap();
    }
    let receipt = TransferCommitReceipt {
        identity: identity.clone(),
        actor: context.actor,
        object: checkpoint.descriptor.sink.clone(),
        storage_owner: "fixture-host-personal-workspace".into(),
        size_bytes: 0,
        sha256: sha256(&[]),
        receipt_id: format!("receipt-{id}"),
        status: TransferCommitStatus::Committed,
    };
    let mut progress = task.progress.clone();
    progress.state = UnifiedTransferState::Completed;
    store
        .save_canonical_task(
            identity,
            &progress,
            task.revision,
            0,
            None,
            Some(&receipt),
            5,
        )
        .unwrap()
}

fn intent() -> ComponentUserDataFinalizationIntent {
    ComponentUserDataFinalizationIntent {
        client_session_id: "a".repeat(32),
        control_idempotency_key: "original-control-intent".into(),
        invocation_fingerprint: sha256(b"original fixed mutation envelope"),
        mutation_sequence: 7,
    }
}

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime; ledger-only synthetic stage receipt"]
fn original_task_finalization_is_single_dispatch_across_crash_ack_loss_and_competing_connections() {
    let mut fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let recovered = PostgresTransferStore::new(fixture.connect());
    let original = intent();
    let mut changed = original.clone();
    changed.control_idempotency_key = "new-control-intent".into();

    // Before claim there is no business result. A confirmed claim with a lost
    // ACK binds the same row but never authorizes a replacement dispatch.
    let task = completed_upload(&store, "claim-ack-lost");
    let identity = &task.descriptor.identity;
    assert_eq!(
        store.observe_canonical_user_data_finalization(identity, &original),
        Ok(None)
    );
    let lost_ack = store
        .claim_canonical_user_data_finalization(identity, &original, task.revision, 10)
        .and_then(|claim| {
            assert!(matches!(claim, Claim::Dispatch(_)));
            Err::<(), _>(CoreError::EffectUncertain)
        });
    assert_eq!(lost_ack, Err(CoreError::EffectUncertain));
    assert_eq!(
        recovered.observe_canonical_user_data_finalization(identity, &original),
        Ok(Some(Phase::Dispatching))
    );
    assert!(matches!(
        recovered.claim_canonical_user_data_finalization(identity, &original, task.revision, 11),
        Ok(Claim::Existing(Phase::Dispatching))
    ));
    assert_eq!(
        recovered
            .claim_canonical_user_data_finalization(identity, &changed, task.revision, 11)
            .err(),
        Some(CoreError::Conflict)
    );

    // A crash after dispatch and before its result is committed is intentionally
    // still unknown. This test does not assert a native business effect.
    let task = completed_upload(&store, "business-result-lost");
    let identity = &task.descriptor.identity;
    let Claim::Dispatch(claim) = store
        .claim_canonical_user_data_finalization(identity, &original, task.revision, 12)
        .unwrap()
    else {
        panic!("first confirmed claim must own dispatch");
    };
    drop(claim);
    assert!(matches!(
        recovered.claim_canonical_user_data_finalization(identity, &original, task.revision, 13),
        Ok(Claim::Existing(Phase::Dispatching))
    ));

    // Applied persisted with a lost ACK is recovered by read only, even from
    // another connection and an old revision. Progress saves cannot erase it.
    let task = completed_upload(&store, "applied-ack-lost");
    let identity = &task.descriptor.identity;
    let Claim::Dispatch(claim) = store
        .claim_canonical_user_data_finalization(identity, &original, task.revision, 14)
        .unwrap()
    else {
        panic!("first confirmed claim must own dispatch");
    };
    let applied_ack = store
        .finish_canonical_user_data_finalization(&claim, Phase::Applied, 15)
        .and_then(|_| Err::<(), _>(CoreError::EffectUncertain));
    assert_eq!(applied_ack, Err(CoreError::EffectUncertain));
    drop(claim);
    assert_eq!(
        recovered.observe_canonical_user_data_finalization(identity, &original),
        Ok(Some(Phase::Applied))
    );
    assert!(matches!(
        recovered.claim_canonical_user_data_finalization(identity, &original, task.revision, 16),
        Ok(Claim::Existing(Phase::Applied))
    ));
    assert_eq!(
        recovered.observe_canonical_user_data_finalization(identity, &changed),
        Err(CoreError::Conflict)
    );
    assert_eq!(
        store
            .save_canonical_task(
                identity,
                &task.progress,
                task.revision,
                0,
                None,
                task.receipt.as_ref(),
                17
            )
            .err(),
        Some(CoreError::Conflict)
    );
    let current = recovered.canonical_task(identity).unwrap().unwrap();
    let after_save = store
        .save_canonical_task(
            identity,
            &current.progress,
            current.revision,
            0,
            None,
            current.receipt.as_ref(),
            18,
        )
        .unwrap();
    assert_eq!(
        after_save.userdata_finalization,
        current.userdata_finalization
    );
    assert_eq!(after_save.receipt, task.receipt);

    let task = completed_upload(&store, "definitive-not-applied");
    let identity = &task.descriptor.identity;
    let Claim::Dispatch(claim) = store
        .claim_canonical_user_data_finalization(identity, &original, task.revision, 19)
        .unwrap()
    else {
        panic!("first confirmed claim must own dispatch");
    };
    store
        .finish_canonical_user_data_finalization(&claim, Phase::NotApplied, 20)
        .unwrap();
    assert!(matches!(
        recovered.claim_canonical_user_data_finalization(identity, &original, task.revision, 21),
        Ok(Claim::Existing(Phase::NotApplied))
    ));
    assert_eq!(
        recovered
            .claim_canonical_user_data_finalization(identity, &changed, task.revision, 21)
            .err(),
        Some(CoreError::Conflict)
    );
    assert_eq!(
        store.finish_canonical_user_data_finalization(&claim, Phase::Applied, 22),
        Err(CoreError::Conflict)
    );

    // Two independent PostgreSQL connections racing the same exact intent
    // produce one dispatch capability and one existing Dispatching result.
    let task = completed_upload(&store, "concurrent-original-claim");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let outcomes = std::thread::scope(|scope| {
        let first = PostgresTransferStore::new(fixture.connect());
        let second = PostgresTransferStore::new(fixture.connect());
        let first_barrier = barrier.clone();
        let identity = &task.descriptor.identity;
        let first_intent = &original;
        let second_intent = &original;
        let revision = task.revision;
        let a = scope.spawn(move || {
            first_barrier.wait();
            first.claim_canonical_user_data_finalization(identity, first_intent, revision, 23)
        });
        let b = scope.spawn(move || {
            barrier.wait();
            second.claim_canonical_user_data_finalization(identity, second_intent, revision, 23)
        });
        [a.join().unwrap().unwrap(), b.join().unwrap().unwrap()]
    });
    assert_eq!(
        outcomes
            .iter()
            .filter(|claim| matches!(claim, Claim::Dispatch(_)))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|claim| matches!(claim, Claim::Existing(Phase::Dispatching)))
            .count(),
        1
    );
    drop(outcomes);
    drop(recovered);
    drop(store);
    fixture.finish();
}
