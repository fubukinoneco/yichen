use super::*;
use yichen_contracts::{
    PdiHostSourceRefV1, PdiSoftwareSourceRefV1, PersonalAppearanceTransferAsset,
    PersonalAppearanceTransferBinding,
};
use yichen_transfer::{CanonicalTransferPreparation, CanonicalTransferPurpose, CanonicalTransferTask};

fn personal_binding() -> PersonalAppearanceTransferBinding {
    PersonalAppearanceTransferBinding {
        host_source_ref: PdiHostSourceRefV1 {
            person_id: "a".repeat(64),
            device_id: "b".repeat(32),
            source_workspace_id: "original-host/workspace".into(),
        },
        source_ref: PdiSoftwareSourceRefV1 {
            person_id: "a".repeat(64),
            device_id: "c".repeat(32),
            source_workspace_id: "original-source/workspace".into(),
            software_id: "beichen".into(),
        },
        content_version: "d".repeat(64),
        asset: PersonalAppearanceTransferAsset {
            asset_id: "e".repeat(32),
            sha256: "f".repeat(64),
            byte_length: 1,
            mime_type: "image/png".into(),
        },
    }
}

fn personal_transfer(
    binding: PersonalAppearanceTransferBinding,
    id: &str,
) -> (CanonicalTransferPurpose, TransferResumeState, AuthenticatedTransferContext, TransferReceiverIntent) {
    binding.validate().unwrap();
    let context = AuthenticatedTransferContext {
        source_id: binding.source_id().unwrap(),
        actor: TransferActor::TrustedDevice {
            owner_id: binding.host_source_ref.person_id.clone(),
            device_id: binding.source_ref.device_id.clone(),
        },
        session_binding: "original-pdi-session".into(),
        connection_epoch: 7,
    };
    let sink = TransferObjectRef {
        domain: "pixel.appearance".into(),
        object_id: "native-receiver-staging".into(),
        version: binding.asset.sha256.clone(),
        binding_generation: 1,
    };
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: context.source_id.clone(),
            transfer_id: id.into(),
            idempotency_key: format!("operation-{id}"),
        },
        direction: TransferDirection::Download,
        source: binding.object().unwrap(),
        sink: sink.clone(),
        total_bytes: binding.asset.byte_length,
        chunk_bytes: 1,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(binding.asset.sha256.clone()),
    };
    let receiver = TransferReceiverIntent {
        preparation_id: format!("prepare-{id}"),
        device_id: binding.source_ref.device_id.clone(),
        storage_owner: "actual-native-host".into(),
        destination: sink,
    };
    let checkpoint = TransferResumeState {
        descriptor,
        actor: context.actor.clone(),
        staging_id: format!("stage-{id}"),
        state: UnifiedTransferState::Queued,
        verified_chunks: Vec::new(),
        verified_sha256: None,
        expires_at_unix_ms: 1_000,
    };
    let purpose = CanonicalTransferPurpose::PersonalAppearance(binding);
    purpose.validate_task(&checkpoint.descriptor, &context.actor).unwrap();
    (purpose, checkpoint, context, receiver)
}

fn create_prepared(
    store: &PostgresTransferStore,
    purpose: &CanonicalTransferPurpose,
    checkpoint: &TransferResumeState,
    context: &AuthenticatedTransferContext,
    receiver: &TransferReceiverIntent,
    digest: &str,
) -> CanonicalTransferTask {
    let identity = &checkpoint.descriptor.identity;
    store.claim_canonical_intake_with_purpose(identity, &context.actor, digest, Some(purpose)).unwrap();
    store.record_canonical_intake_preparation(identity, &context.actor, digest, purpose,
        &CanonicalTransferPreparation {
            descriptor: checkpoint.descriptor.clone(),
            staging_id: checkpoint.staging_id.clone(),
        }).unwrap();
    store.create_canonical_task_with_purpose(checkpoint, context, digest, Some(receiver),
        Some(purpose), TaskVisibility::Private, None, 1).unwrap()
}

#[test]
#[ignore = "requires isolated PostgreSQL runtime"]
fn personal_appearance_prepared_intake_roundtrips_without_rebinding_original_task() {
    let mut fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let (purpose, checkpoint, context, receiver) = personal_transfer(personal_binding(), "personal-original");
    let digest = sha256(b"original personal appearance download request");
    let identity = &checkpoint.descriptor.identity;
    let task = create_prepared(&store, &purpose, &checkpoint, &context, &receiver, &digest);

    let second = PostgresTransferStore::new(fixture.connect());
    assert_eq!(second.canonical_task_by_operation(identity).unwrap(), Some(task.clone()));
    assert_eq!(second.resume_canonical_task(identity).unwrap(), Some((task.clone(), checkpoint.clone())));
    assert_eq!(task.purpose.as_ref(), Some(&purpose));
    assert_eq!(task.descriptor, checkpoint.descriptor);
    assert_eq!(task.actor, context.actor);
    assert_eq!(task.receiver_intent.as_ref(), Some(&receiver));
    let preparation = CanonicalTransferPreparation {
        descriptor: checkpoint.descriptor.clone(), staging_id: checkpoint.staging_id.clone(),
    };
    assert_eq!(second.canonical_intake_preparation(identity, &context.actor, &digest, &purpose)
        .unwrap().unwrap().preparation, Some(preparation.clone()));
    assert_eq!(create_prepared(&second, &purpose, &checkpoint, &context, &receiver, &digest), task);

    let mut changed_source = checkpoint.clone();
    changed_source.descriptor.source.version = "0".repeat(64);
    assert_eq!(second.record_canonical_intake_preparation(identity, &context.actor, &digest, &purpose,
        &CanonicalTransferPreparation { descriptor: changed_source.descriptor.clone(),
            staging_id: checkpoint.staging_id.clone() }), Err(CoreError::Conflict));
    assert_eq!(second.create_canonical_task_with_purpose(&changed_source, &context, &digest,
        Some(&receiver), Some(&purpose), TaskVisibility::Private, None, 2), Err(CoreError::Conflict));

    let mut changed_purpose = purpose.clone();
    let CanonicalTransferPurpose::PersonalAppearance(binding) = &mut changed_purpose else { unreachable!() };
    binding.content_version = "0".repeat(64);
    assert_eq!(second.claim_canonical_intake_with_purpose(identity, &context.actor, &digest,
        Some(&changed_purpose)), Err(CoreError::Conflict));
    assert_eq!(second.canonical_intake_preparation(identity, &context.actor, &digest,
        &changed_purpose).err(), Some(CoreError::Conflict));
    assert_eq!(second.create_canonical_task_with_purpose(&checkpoint, &context, &digest,
        Some(&receiver), Some(&changed_purpose), TaskVisibility::Private, None, 2), Err(CoreError::Conflict));

    let other_actor = TransferActor::TrustedDevice { owner_id: "a".repeat(64), device_id: "9".repeat(32) };
    assert_eq!(second.claim_canonical_intake_with_purpose(identity, &other_actor, &digest,
        Some(&purpose)), Err(CoreError::Conflict));
    assert_eq!(second.record_canonical_intake_preparation(identity, &other_actor, &digest, &purpose,
        &preparation), Err(CoreError::Conflict));
    let mut other_checkpoint = checkpoint.clone();
    other_checkpoint.actor = other_actor.clone();
    let mut other_context = context.clone();
    other_context.actor = other_actor;
    let mut other_receiver = receiver.clone();
    other_receiver.device_id = "9".repeat(32);
    assert_eq!(second.create_canonical_task_with_purpose(&other_checkpoint, &other_context, &digest,
        Some(&other_receiver), Some(&purpose), TaskVisibility::Private, None, 2), Err(CoreError::Conflict));
    assert_eq!(second.canonical_task(identity).unwrap(), Some(task));
    assert_eq!(second.canonical_intake_preparation(identity, &context.actor, &digest, &purpose)
        .unwrap().unwrap().preparation, Some(preparation.clone()));

    let mut inspect = fixture.connect();
    let row = inspect.query_one("SELECT source_id,actor_json,request_sha256,purpose_json,preparation_json
        FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND idempotency_key=$2",
        &[&identity.source_id, &identity.idempotency_key]).unwrap();
    assert_eq!(row.get::<_, String>(0), context.source_id);
    assert_eq!(row.get::<_, serde_json::Value>(1), serde_json::to_value(&context.actor).unwrap());
    assert_eq!(row.get::<_, String>(2), digest);
    assert_eq!(row.get::<_, serde_json::Value>(3), serde_json::to_value(&purpose).unwrap());
    assert_eq!(row.get::<_, serde_json::Value>(4), serde_json::to_value(&preparation).unwrap());
    drop(inspect);
    drop(second);
    drop(store);
    fixture.finish();
}

fn schema_purpose_at_bytes(client: &mut postgres::Client, kind: &str, target: usize) -> serde_json::Value {
    let mut value = serde_json::json!({"kind": kind, "binding": {"padding": ""}});
    let length: i32 = client.query_one("SELECT octet_length($1::jsonb::text)", &[&value]).unwrap().get(0);
    value["binding"]["padding"] = "x".repeat(target.checked_sub(length as usize).unwrap()).into();
    let actual: i32 = client.query_one("SELECT octet_length($1::jsonb::text)", &[&value]).unwrap().get(0);
    assert_eq!(actual as usize, target);
    value
}

fn assert_schema_insert(
    client: &mut postgres::Client,
    identity: &UnifiedTransferIdentity,
    purpose: &serde_json::Value,
    allowed: bool,
) {
    // Synthetic INSERTs isolate the migration CHECK, not production admission.
    for (table, constraint, sql) in [
        ("canonical_intakes", "canonical_intake_purpose_bounded",
            "INSERT INTO yichen_transfer.canonical_intakes
             (source_id,transfer_id,idempotency_key,actor_json,request_sha256,purpose_json)
             SELECT source_id,'schema-probe','schema-probe',actor_json,request_sha256,$3
             FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND transfer_id=$2"),
        ("canonical_tasks", "canonical_task_purpose_bounded",
            "INSERT INTO yichen_transfer.canonical_tasks
             (source_id,transfer_id,idempotency_key,descriptor_json,actor_json,staging_id,
              expires_at_unix_ms,progress_json,visibility,revision,request_sha256,purpose_json,
              created_at_unix_ms,updated_at_unix_ms,last_activity_at_unix_ms)
             SELECT source_id,'schema-probe','schema-probe',descriptor_json,actor_json,staging_id,
              expires_at_unix_ms,progress_json,visibility,revision,request_sha256,$3,
              created_at_unix_ms,updated_at_unix_ms,last_activity_at_unix_ms
             FROM yichen_transfer.canonical_tasks WHERE source_id=$1 AND transfer_id=$2"),
    ] {
        let mut tx = client.transaction().unwrap();
        let result = tx.execute(sql, &[&identity.source_id, &identity.transfer_id, purpose]);
        if allowed {
            assert_eq!(result.unwrap(), 1, "{table} must accept its exact byte boundary");
        } else {
            let error = result.expect_err("oversized schema probe must fail");
            assert_eq!(error.code(), Some(&postgres::error::SqlState::CHECK_VIOLATION), "{table}: {error}");
            assert_eq!(error.as_db_error().unwrap().constraint(), Some(constraint));
        }
        tx.rollback().unwrap();
    }
}

#[test]
#[ignore = "requires isolated PostgreSQL runtime"]
fn personal_appearance_migration_8_bounds_both_purpose_columns_without_widening_old_kinds() {
    let mut fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let mut binding = personal_binding();
    // Both original validators permit 512 UTF-8 bytes. Quote/backslash is the
    // maximum JSON escape expansion; controls and longer workspaces are invalid.
    binding.host_source_ref.source_workspace_id = "\\".repeat(512);
    binding.source_ref.source_workspace_id = "\"".repeat(512);
    let (purpose, checkpoint, context, receiver) = personal_transfer(binding, "personal-escaped");
    let encoded = serde_json::to_vec(&purpose).unwrap();
    assert!(encoded.len() > 2_048 && encoded.len() <= 4_096);
    let digest = sha256(b"original escaped-workspace download request");
    let task = create_prepared(&store, &purpose, &checkpoint, &context, &receiver, &digest);
    let second = PostgresTransferStore::new(fixture.connect());
    assert_eq!(second.canonical_task(&checkpoint.descriptor.identity).unwrap(), Some(task));
    assert_eq!(second.canonical_intake_preparation(&checkpoint.descriptor.identity, &context.actor,
        &digest, &purpose).unwrap().unwrap().preparation.unwrap().descriptor, checkpoint.descriptor);

    let mut inspect = fixture.connect();
    let applied: bool = inspect.query_one("SELECT EXISTS (SELECT 1 FROM yichen_runtime.schema_migrations
        WHERE module_name='yichen.transfer' AND version=8)", &[]).unwrap().get(0);
    assert!(applied, "fresh fixture applied the original migration set through version 8");
    let identity = &checkpoint.descriptor.identity;
    let rows = inspect.query("SELECT purpose_json,octet_length(purpose_json::text)
        FROM yichen_transfer.canonical_intakes WHERE source_id=$1 AND transfer_id=$2
        UNION ALL SELECT purpose_json,octet_length(purpose_json::text)
        FROM yichen_transfer.canonical_tasks WHERE source_id=$1 AND transfer_id=$2",
        &[&identity.source_id, &identity.transfer_id]).unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.get::<_, serde_json::Value>(0), serde_json::to_value(&purpose).unwrap());
        let bytes: i32 = row.get(1);
        assert!(bytes > 2_048 && bytes <= 4_096);
    }
    // These deliberately padded shapes are schema-only evidence. They do not
    // pretend to be valid binding values accepted by the production store.
    for (kind, boundary) in [("personal_appearance", 4_096), ("component_asset_upload", 2_048)] {
        for (bytes, allowed) in [(boundary, true), (boundary + 1, false)] {
            let value = schema_purpose_at_bytes(&mut inspect, kind, bytes);
            assert_schema_insert(&mut inspect, identity, &value, allowed);
        }
    }
    assert_eq!(second.canonical_task(identity).unwrap().unwrap().purpose, Some(purpose));
    drop(inspect);
    drop(second);
    drop(store);
    fixture.finish();
}
