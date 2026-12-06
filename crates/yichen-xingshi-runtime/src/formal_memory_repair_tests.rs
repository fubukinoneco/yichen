use super::*;
use crate::{
    FormalMemoryM01PageEntry, FormalMemoryM01PageRequest, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiMigrationCapture,
};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn m01_entry(sequence: u64, text: &str) -> FormalMemoryM01PageEntry {
    let information_id = format!("compound-repair-synthetic-{sequence}");
    let mut snapshot = json!({"schema_name":"beichen.final_standard_information","schema_version":"1.0",
        "information_id":information_id,"category":"human_message","direction":"inbound",
        "received_at":"2026-10-16T00:00:00Z","sent_at":null,"observed_at":null,"experience_order":sequence,
        "path":{"ingress_domain":"external_channel","stable_endpoint":"synthetic.endpoint","activity_scope":"compound-fixture"},
        "actor":{"kind":"human","channel_account_id":"compound-synthetic-actor"},
        "target":{"kind":"direct_session","target_id":"compound-target","thread_id":"compound-thread"},
        "audience":{"visibility":"direct","channel_account_ids":[]},
        "content":[{"kind":"text","part_id":"synthetic-text","text":text}],"relations":[],
        "identity":{"status":"resolved","revision":"synthetic-identity-v1","evidence":[]},
        "governance":{"status":"resolved","revision":"synthetic-governance-v1","evidence":[],"administrative_identity":false},
        "completeness":{"status":"complete","reasons":[]},"runtime":{"run_id":"synthetic-compound-run"},
        "source_proof":{"adapter":"synthetic-test","connector_id":"synthetic-connector","external_message_id":information_id},
        "raw_evidence":{"status":"durable","sha256":digest(text.as_bytes()),"reference":format!("synthetic-evidence-{sequence}")},
        "source_revision":"synthetic-v1"});
    let final_hash = canonical_sha256(&snapshot).unwrap();
    snapshot["final_hash"] = json!(final_hash);
    FormalMemoryM01PageEntry {
        origin_m01_seq: sequence,
        information_id,
        final_hash,
        journal_content_hash: digest(format!("synthetic-journal-{sequence}").as_bytes()),
        inline_snapshot: snapshot,
    }
}

fn captured_materials(
    capture: &PostgresXingshiMigrationCapture,
    workspace: &str,
    memory: &str,
) -> Vec<AuthenticatedFormalMemoryMaterial> {
    let catalog = capture.catalog().unwrap();
    let mut materials = Vec::new();
    for relation in catalog.iter().filter(|relation| {
        FORMAL_MEMORY_REPAIR_RELATIONS.contains(&relation.relation_name.as_str())
    }) {
        let mut bytes = Vec::new();
        let receipt = capture
            .capture(
                relation,
                &mut bytes,
                crate::MigrationCaptureBudget {
                    maximum_bytes: 67_108_864,
                    deadline: Duration::from_secs(20),
                },
                1,
                &mut || Ok(()),
            )
            .unwrap();
        let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
        let header: Value = serde_json::from_slice(&bytes[..split]).unwrap();
        let mut csv = csv::ReaderBuilder::new()
            .has_headers(false)
            .from_reader(&bytes[split + 1..]);
        let rows = csv
            .records()
            .map(|record| serde_json::from_str::<Value>(&record.unwrap()[0]).unwrap())
            .filter(|row| {
                row["workspace_id"] == workspace
                    && row["canonical_memory_id"] == memory
                    && (row.get("payload_kind").is_none()
                        || row["payload_kind"] == "record"
                        || row["payload_kind"] == "input")
            })
            .collect();
        materials.push(AuthenticatedFormalMemoryMaterial {
            provenance: FormalMemoryRepairMaterialProvenance {
                relation_name: relation.relation_name.clone(),
                material_id: receipt.source_id,
                material_sha256: receipt.sha256,
                captured_at_unix_ms: 1,
                schema_sha256: receipt.schema_sha256,
            },
            header,
            rows,
        });
    }
    materials
}

fn source_from_capture(
    capture: &PostgresXingshiMigrationCapture,
    workspace: &str,
    memory: &str,
) -> VerifiedFormalMemoryRepairSource {
    VerifiedFormalMemoryRepairSource::from_authenticated_materials(
        "a".repeat(64),
        "b".repeat(64),
        "synthetic-formal-identity".to_owned(),
        workspace.to_owned(),
        memory,
        captured_materials(capture, workspace, memory),
    )
    .unwrap()
}

fn reauth(request: &FormalMemoryRepairRequest) -> VerifiedFormalMemoryMaintenanceReauth {
    let hash = formal_memory_repair_candidate_sha256(request).unwrap();
    VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: format!("synthetic-reauth-{}", request.repair_attempt_id),
        actor_person_id: request.actor_person_id.clone(),
        proposal_id: format!("memrepair:{}", &hash[..32]),
        candidate_sha256: hash,
        purpose: FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".to_owned(),
        credential_revision: 1,
        issued_at_unix_ms: request.now_unix_ms - 1,
        expires_at_unix_ms: request.now_unix_ms + 30_000,
        authentication_source: PrivilegedReauthAuthenticationSource::GovernancePasswordV1 {},
    }
}

fn request(
    store: &PostgresXingshiFormalStore,
    source: &VerifiedFormalMemoryRepairSource,
    attempt: &str,
    now: u64,
) -> FormalMemoryRepairRequest {
    let workspace = source.provenance.workspace_id.clone();
    let memory = source.closure.record["canonical_memory_id"]
        .as_str()
        .unwrap()
        .to_owned();
    FormalMemoryRepairRequest {
        repair_attempt_id: attempt.to_owned(),
        workspace_id: workspace.clone(),
        canonical_memory_id: memory.clone(),
        expected_physical_sha256: store
            .inspect_formal_memory_repair(&workspace, &memory)
            .unwrap()
            .physical_sha256,
        source: source.provenance.clone(),
        reason: "Recover only this synthetic canonical memory".to_owned(),
        actor_person_id: "synthetic-governance-person".to_owned(),
        now_unix_ms: now,
    }
}

#[test]
fn compound_payload_decoder_checks_count_offset_hash_utf8_and_absence_cas() {
    let payload = br#"{"organizer_input_json":{"synthetic":"complete"}}"#;
    let manifest = json!({"schema_version":1,"codec":"postgres-jsonb-text.utf8.v1","payload_kind":"input",
        "canonical_memory_id":"synthetic","payload_revision":7,"total_bytes":payload.len(),"segment_count":1,"sha256":digest(payload)});
    let physical = json!({"workspace_id":"workspace","canonical_memory_id":"synthetic","input_revision":7,
        "organizer_input_json":{},"payload_storage":"segmented","payload_manifest_json":manifest,"payload_write_fields":[]});
    let hex = payload
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let segment = json!({"workspace_id":"workspace","canonical_memory_id":"synthetic","payload_kind":"input","payload_revision":7,
        "segment_index":0,"byte_offset":0,"payload":format!("\\x{hex}"),"payload_sha256":digest(payload)});
    assert_eq!(
        decode_payload(
            &physical,
            "input",
            "input_revision",
            &[segment.clone()],
            false
        )
        .unwrap()["organizer_input_json"]["synthetic"],
        "complete"
    );
    assert!(decode_payload(&physical, "input", "input_revision", &[], false).is_err());
    let mut damaged = segment.clone();
    damaged["byte_offset"] = json!(1);
    assert!(decode_payload(&physical, "input", "input_revision", &[damaged], false).is_err());
    let mut invalid_utf8 = physical.clone();
    invalid_utf8["payload_manifest_json"]["total_bytes"] = json!(1);
    invalid_utf8["payload_manifest_json"]["sha256"] = json!(digest(&[255]));
    let invalid_piece = json!({"workspace_id":"workspace","canonical_memory_id":"synthetic","payload_kind":"input","payload_revision":7,
        "segment_index":0,"byte_offset":0,"payload":"\\xff","payload_sha256":digest(&[255])});
    assert_eq!(
        decode_payload(
            &invalid_utf8,
            "input",
            "input_revision",
            &[invalid_piece],
            false
        )
        .unwrap_err()
        .diagnostic_code(),
        "xingshi.repair.source_payload_utf8_invalid"
    );
    let mut damaged = segment;
    damaged["payload_sha256"] = json!("0".repeat(64));
    assert!(decode_payload(&physical, "input", "input_revision", &[damaged], false).is_err());
    let mut rows = BTreeMap::from([("parent".to_owned(), Vec::new())]);
    let absent = physical_hash(&rows).unwrap();
    rows.get_mut("parent").unwrap().push(json!({"id":"parent"}));
    assert_ne!(absent, physical_hash(&rows).unwrap());
}

#[test]
fn compound_schema_adapter_never_discards_unknown_fields_or_unknown_codec() {
    let row = json!({"workspace_id":"w","canonical_memory_id":"m","input_revision":1,
        "organizer_input_json":{"zones":{"body_parts":[{}]}},"payload_storage":"unknown-v99","payload_manifest_json":null});
    assert!(decode_payload(&row, "input", "input_revision", &[], false).is_err());
    let row = json!({"workspace_id":"w","canonical_memory_id":"m","input_revision":1,"organizer_input_json":{},"unknown_field":1});
    assert!(validate_row_shape("formal_memory_organizer_inputs", &row, true).is_err());
    assert!(!crate::XINGSHI_REFERENCE_ROW_REPAIR_TABLES.contains(&"formal_memory_records"));
    let migration = formal_memory_repair_migration_set().unwrap();
    assert_eq!(migration.migrations().len(), 1);
    assert!(
        include_str!("formal_memory_repair_receipts_v1.sql")
            .contains("REVOKE ALL ON SCHEMA yichen_xingshi_repair FROM PUBLIC")
    );
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates only a fresh owned nonce cluster, no model or old data"]
fn compound_memory_real_pg_missing_corrupt_parent_cas_concurrency_and_v4() {
    use yichen_postgres_runtime::{
        BootstrapCredential, DatabaseTarget, MigrationModuleId, MigrationSet,
        PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey,
    };
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit synthetic runtime"),
    );
    let nonce = digest(
        format!(
            "{}:{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
        .as_bytes(),
    );
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.validation/r11-20261016")
        .join(format!("compound-owner-{}", &nonce[..24]));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    println!(
        "fresh owned compound repair PG fixture retained: {}",
        root.display()
    );
    let credential = BootstrapCredential::from_secret(digest(nonce.as_bytes())).unwrap();
    let cluster = root.join("cluster");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let catalog = manager.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new(nonce[..32].to_owned()).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).unwrap();
    let all = crate::xingshi_formal_migration_set().unwrap();
    let v4 = MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.formal").unwrap(),
        all.migrations()[..4].to_vec(),
    )
    .unwrap();
    catalog.apply_migrations(&target, &v4).unwrap();
    let workspace = "compound-synthetic-workspace";
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    store
        .upsert_settings(crate::UpsertFormalSettingsRequest {
            workspace_id: workspace.to_owned(),
            enabled: false,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: crate::XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .unwrap();
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(),
            lease_id: "compound-ingest".to_owned(),
            holder_id: "compound-fixture".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000,
            now_unix_ms: now,
        })
        .unwrap();
    let page = |cursor: u64, entries: Vec<FormalMemoryM01PageEntry>| FormalMemoryM01PageRequest {
        workspace_id: workspace.to_owned(),
        write_lease_id: "compound-ingest".to_owned(),
        source_cursor: cursor,
        next_source_cursor: cursor + entries.len() as u64,
        source_high_watermark: cursor + entries.len() as u64,
        entries,
        ingested_at_unix_ms: now + cursor + 1,
    };
    let old_id = store
        .ingest_formal_memory_page(page(0, vec![m01_entry(1, "Known actual v4 inline source")]))
        .unwrap()
        .canonical_memory_ids[0]
        .clone();
    let capture = PostgresXingshiMigrationCapture::new(
        catalog.connect(&target).unwrap(),
        workspace.to_owned(),
    )
    .unwrap();
    let old_source = source_from_capture(&capture, workspace, &old_id);
    assert_eq!(old_source.provenance.codec, "formal-memory-v4-inline");
    catalog.apply_migrations(&target, &all).unwrap();
    catalog
        .apply_migrations(&target, &formal_memory_repair_migration_set().unwrap())
        .unwrap();
    let large_text = "\u{4e2d}\u{6587} compound synthetic body ".repeat(12_000);
    let id = store
        .ingest_formal_memory_page(page(1, vec![m01_entry(2, &large_text)]))
        .unwrap()
        .canonical_memory_ids[0]
        .clone();
    let source = source_from_capture(&capture, workspace, &id);
    assert_eq!(source.provenance.codec, "formal-memory-v5-v6-physical");
    let incomplete = captured_materials(&capture, workspace, &id)
        .into_iter()
        .filter(|material| material.provenance.relation_name != "formal_memory_source_receipts")
        .collect();
    assert_eq!(
        VerifiedFormalMemoryRepairSource::from_authenticated_materials(
            "a".repeat(64),
            "b".repeat(64),
            "synthetic-formal-identity".to_owned(),
            workspace.to_owned(),
            &id,
            incomplete
        )
        .err()
        .unwrap()
        .diagnostic_code(),
        "xingshi.repair.source_missing_relation"
    );
    let t1 = store
        .ingest_formal_memory_page(page(
            2,
            vec![m01_entry(
                3,
                "Healthy newer T1 object must remain byte-for-byte intact",
            )],
        ))
        .unwrap()
        .canonical_memory_ids[0]
        .clone();
    let mut inspect = catalog.connect(&target).unwrap();
    let healthy = physical_rows(&mut inspect, workspace, &t1).unwrap();
    let heads:Value=inspect.query_one("SELECT jsonb_build_object('input', (SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_organizer_commit_heads m WHERE workspace_id=$1),
        'm01',(SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_m01_watermarks m WHERE workspace_id=$1))",&[&workspace]).unwrap().get(0);
    assert_eq!(inspect.query_one("SELECT payload_storage FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap().get::<_,String>(0),"segmented");
    for (attempt, kind) in [
        ("missing-record-segment", "record"),
        ("missing-input-segment", "input"),
    ] {
        inspect.execute("DELETE FROM yichen_xingshi.formal_memory_payload_segments WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind=$3 AND segment_index=0",&[&workspace,&id,&kind]).unwrap();
        let inspection = store.inspect_formal_memory_repair(workspace, &id).unwrap();
        assert!(
            inspection
                .issues
                .contains(&format!("{kind}_payload_invalid"))
        );
        assert!(
            store
                .formal_memory_maintenance_target(workspace, &id)
                .is_err()
                || kind == "input"
        );
        let request = request(&store, &source, attempt, now + 10);
        let receipt = store
            .repair_formal_memory(&request, &source, &reauth(&request))
            .unwrap();
        assert_eq!(receipt.disposition, FormalMemoryRepairDisposition::Repaired);
        assert_eq!(
            receipt.logical_readback_sha256,
            source.provenance.logical_sha256
        );
        assert_eq!(
            store
                .repair_formal_memory(&request, &source, &reauth(&request))
                .unwrap()
                .disposition,
            FormalMemoryRepairDisposition::Existing
        );
        assert_eq!(
            store
                .formal_memory_repair_status(&request)
                .unwrap()
                .unwrap()
                .repair_attempt_id,
            attempt
        );
    }
    // Byte offset corruption is different from a missing segment and remains
    // observable before the owner replaces all necessary logical fields.
    inspect.execute("UPDATE yichen_xingshi.formal_memory_payload_segments SET byte_offset=byte_offset+1 WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='input' AND segment_index=0",&[&workspace,&id]).unwrap();
    let req = request(&store, &source, "corrupt-offset", now + 11);
    store
        .repair_formal_memory(&req, &source, &reauth(&req))
        .unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_revisions WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_organizer_inputs WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_source_receipts WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_identity_aliases WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_identity_registry WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    let missing_registry = request(&store, &source, "missing-registry-closure", now + 12);
    assert!(
        store
            .inspect_formal_memory_repair(workspace, &id)
            .unwrap()
            .issues
            .contains(&"missing_registry".to_owned())
    );
    store
        .repair_formal_memory(&missing_registry, &source, &reauth(&missing_registry))
        .unwrap();
    // Missing record and revision parents are reconstructed under the same
    // aggregate CAS; SQL below only creates the explicitly declared damage.
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_revisions WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&id]).unwrap();
    let req = request(&store, &source, "missing-parent", now + 12);
    assert!(
        store
            .inspect_formal_memory_repair(workspace, &id)
            .unwrap()
            .issues
            .contains(&"missing_record".to_owned())
    );
    store
        .repair_formal_memory(&req, &source, &reauth(&req))
        .unwrap();
    let stale = request(&store, &source, "stale-aggregate", now + 13);
    inspect.execute("UPDATE yichen_xingshi.formal_memory_payload_segments SET byte_offset=byte_offset+1 WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='record' AND segment_index=0",&[&workspace,&id]).unwrap();
    assert_eq!(
        store
            .repair_formal_memory(&stale, &source, &reauth(&stale))
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert!(store.formal_memory_repair_status(&stale).unwrap().is_none());
    let before = physical_rows(&mut inspect, workspace, &id).unwrap();
    inspect.batch_execute("CREATE FUNCTION yichen_xingshi_repair.synthetic_fail_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
        IF NEW.repair_attempt_id='rollback-receipt-failure' THEN RAISE EXCEPTION 'synthetic receipt persistence failure'; END IF; RETURN NEW; END; $$;
        CREATE TRIGGER synthetic_fail_receipt BEFORE INSERT ON yichen_xingshi_repair.formal_memory_receipts
        FOR EACH ROW EXECUTE FUNCTION yichen_xingshi_repair.synthetic_fail_receipt();").unwrap();
    let rollback = request(&store, &source, "rollback-receipt-failure", now + 13);
    assert!(
        store
            .repair_formal_memory(&rollback, &source, &reauth(&rollback))
            .is_err()
    );
    assert_eq!(
        physical_rows(&mut inspect, workspace, &id).unwrap(),
        before,
        "receipt failure rolls back segments and parents together"
    );
    assert!(
        store
            .formal_memory_repair_status(&rollback)
            .unwrap()
            .is_none()
    );
    inspect
        .batch_execute(
            "DROP TRIGGER synthetic_fail_receipt ON yichen_xingshi_repair.formal_memory_receipts;
        DROP FUNCTION yichen_xingshi_repair.synthetic_fail_receipt();",
        )
        .unwrap();
    let mut incomplete = source.closure.clone();
    incomplete.input["organizer_input_sha256"] = json!("0".repeat(64));
    assert!(validate_closure(&incomplete, workspace, &id).is_err());
    let mut missing_alias = source.closure.clone();
    missing_alias.aliases.clear();
    assert_eq!(
        validate_closure(&missing_alias, workspace, &id)
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.repair.source_missing_origin_alias"
    );
    let mut wrong_scope = source.closure.clone();
    wrong_scope.source_receipt["workspace_id"] = json!("foreign-workspace");
    assert!(validate_closure(&wrong_scope, workspace, &id).is_err());
    assert_eq!(
        physical_rows(&mut inspect, workspace, &id).unwrap(),
        before,
        "source rejection has zero writes"
    );
    // At most one distinct successful attempt may win a shared physical CAS.
    let first = request(&store, &source, "concurrent-a", now + 14);
    let mut second = first.clone();
    second.repair_attempt_id = "concurrent-b".to_owned();
    let a = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let b = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let outcomes = std::thread::scope(|scope| {
        let ba = barrier.clone();
        let bb = barrier.clone();
        let source_ref = &source;
        let aa = scope.spawn(move || {
            ba.wait();
            a.repair_formal_memory(&first, source_ref, &reauth(&first))
        });
        let ab = scope.spawn(move || {
            bb.wait();
            b.repair_formal_memory(&second, source_ref, &reauth(&second))
        });
        barrier.wait();
        vec![aa.join().unwrap(), ab.join().unwrap()]
    });
    assert_eq!(
        outcomes.iter().filter(|outcome| outcome.is_ok()).count(),
        1,
        "{outcomes:?}"
    );
    let healthy_attempt = request(&store, &source, "reject-healthy-new-attempt", now + 15);
    assert_eq!(
        store
            .repair_formal_memory(&healthy_attempt, &source, &reauth(&healthy_attempt))
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.repair.target_healthy"
    );
    assert!(
        store
            .formal_memory_repair_status(&healthy_attempt)
            .unwrap()
            .is_none()
    );
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_identity_aliases WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&workspace,&id]).unwrap();
    assert!(
        store
            .inspect_formal_memory_repair(workspace, &id)
            .unwrap()
            .issues
            .contains(&"missing_origin_alias".to_owned())
    );
    let missing_alias = request(&store, &source, "missing-required-alias", now + 15);
    store
        .repair_formal_memory(&missing_alias, &source, &reauth(&missing_alias))
        .unwrap();
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&workspace,&old_id]).unwrap();
    let legacy = request(&store, &old_source, "known-v4-inline", now + 15);
    store
        .repair_formal_memory(&legacy, &old_source, &reauth(&legacy))
        .unwrap();
    assert_eq!(
        physical_rows(&mut inspect, workspace, &t1).unwrap(),
        healthy
    );
    let after_heads:Value=inspect.query_one("SELECT jsonb_build_object('input', (SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_organizer_commit_heads m WHERE workspace_id=$1),
        'm01',(SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_m01_watermarks m WHERE workspace_id=$1))",&[&workspace]).unwrap().get(0);
    assert_eq!(
        after_heads, heads,
        "physical repair cannot rewrite either global cursor"
    );
    let stale_owner = request(&store, &source, "owner-mutation-stale", now + 20);
    let target = store
        .formal_memory_maintenance_target(workspace, &id)
        .unwrap();
    let mut zones = target.zones;
    zones.body_parts[0]["text"] = json!("Legitimate newer owner maintenance after proposal");
    let maintenance = crate::FormalMemoryMaintenanceRequest {
        workspace_id: workspace.to_owned(),
        canonical_memory_id: id.clone(),
        expected_revision: target.revision,
        action: crate::FormalMemoryMaintenanceAction::Update,
        zones: Some(zones),
        reason: "Synthetic actual owner update for stale repair CAS".to_owned(),
        actor_person_id: "synthetic-governance-person".to_owned(),
        now_unix_ms: now + 21,
    };
    let maintenance_hash = crate::formal_memory_maintenance_candidate_sha256(&maintenance).unwrap();
    let maintenance_reauth = VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: "synthetic-maintenance-reauth".to_owned(),
        actor_person_id: maintenance.actor_person_id.clone(),
        proposal_id: format!("memmaint:{}", &maintenance_hash[..32]),
        candidate_sha256: maintenance_hash,
        purpose: FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".to_owned(),
        credential_revision: 1,
        issued_at_unix_ms: now + 20,
        expires_at_unix_ms: now + 30_000,
        authentication_source: PrivilegedReauthAuthenticationSource::GovernancePasswordV1 {},
    };
    let newer_target = store
        .maintain_formal_memory(&maintenance, &maintenance_reauth)
        .unwrap()
        .target;
    assert_eq!(
        store
            .repair_formal_memory(&stale_owner, &source, &reauth(&stale_owner))
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    let rollback_newer = request(&store, &source, "reject-newer-logical-revision", now + 22);
    assert_eq!(
        store
            .repair_formal_memory(&rollback_newer, &source, &reauth(&rollback_newer))
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert_eq!(
        store
            .formal_memory_maintenance_target(workspace, &id)
            .unwrap(),
        newer_target
    );
    let newer_source = source_from_capture(&capture, workspace, &id);
    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_payload_segments WHERE workspace_id=$1 AND canonical_memory_id=$2
        AND payload_kind='input' AND payload_revision=$3 AND segment_index=0",&[&workspace,&id,&(source.closure.input["input_revision"].as_i64().unwrap())]).unwrap();
    let historical = request(
        &store,
        &newer_source,
        "historical-damage-not-misreported",
        now + 23,
    );
    let historical_before = physical_rows(&mut inspect, workspace, &id).unwrap();
    assert_eq!(
        store
            .repair_formal_memory(&historical, &newer_source, &reauth(&historical))
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.repair.historical_payload_requires_separate_repair"
    );
    assert_eq!(
        physical_rows(&mut inspect, workspace, &id).unwrap(),
        historical_before
    );
    assert!(
        store
            .formal_memory_repair_status(&historical)
            .unwrap()
            .is_none()
    );
    assert!(inspect.execute("UPDATE yichen_xingshi_repair.formal_memory_receipts SET repaired_at_unix_ms=repaired_at_unix_ms+1",&[]).is_err());
    std::fs::write(root.join("summary.json"),serde_json::to_vec_pretty(&json!({"schema_version":1,"scope":"new_owned_synthetic_pg_not_installation",
        "target":id,"healthy_newer":t1,"known_legacy":old_id,"checks":["record_segment_missing","input_segment_missing","input_offset_corruption",
        "record_and_revision_absent","registry_and_required_children_absent","aggregate_cas_conflict","missing_source_zero_effect",
        "receipt_failure_atomic_rollback","concurrent_one_winner","idempotent_attempt","healthy_t1_retained","known_v4_inline",
        "actual_owner_mutation_stale_cas","reject_backup_rollback_of_newer_revision","source_missing_alias_rejected",
        "target_missing_alias_restored","healthy_target_new_attempt_zero_effect","historical_damage_explicitly_rejected_zero_effect"]})).unwrap()).unwrap();
    drop(inspect);
    drop(capture);
    drop(store);
    drop(catalog);
    manager
        .stop(yichen_runtime::StopReason::UserRequest)
        .unwrap();
    assert!(!cluster.join("postmaster.pid").exists());
}
