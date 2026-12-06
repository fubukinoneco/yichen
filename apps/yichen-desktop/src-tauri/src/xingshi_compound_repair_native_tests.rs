//! New synthetic identity and owned PG only. MemorySecrets are test injection,
//! not evidence of installation DPAPI, a packaged app, or a real model run.
use super::*;
use crate::xingshi_migration_broker::{MigrationPrivateArtifacts, seal_native_export};
use crate::xingshi_migration_package::{MaterialDescriptor, PreparedMaterial};
use std::io::{Read, Seek, Write};
use std::time::Duration;
use yichen_file_native::NativeDirectory;
use yichen_xingshi_runtime::{
    FORMAL_MEMORY_REPAIR_RELATIONS, MigrationCaptureBudget, PostgresXingshiMigrationCapture,
};

pub(super) fn validate_synthetic_final_information(snapshot: &Value) {
    use std::process::{Command, Stdio};
    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let python =
        std::env::var_os("YICHEN_TEST_PYTHON").expect("explicit native fixture Python required");
    let mut child = Command::new(python)
        .arg("-B")
        .arg(project.join("tests/fixtures/r11_native_final_information_validator.py"))
        .current_dir(&project)
        .env("PYTHONPATH", &project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the pure FSI contract validator");
    {
        let mut input = child.stdin.take().unwrap();
        serde_json::to_writer(&mut input, snapshot).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "actual native source does not match FinalStandardInformation: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"validated":true})
    );
}

fn ingest(fixture: &Fixture, sequence: u64, text: &str) -> String {
    let postgres = fixture.app.state::<DesktopPostgresState>();
    let store = postgres.xingshi_formal().unwrap();
    let workspace = fixture.scope.profile.workspace_database_key().to_owned();
    let now = ipc::unix_time_ms().unwrap();
    if sequence == 1 {
        store
            .upsert_settings(UpsertFormalSettingsRequest {
                workspace_id: workspace.clone(),
                enabled: false,
                timezone_name: "UTC".to_owned(),
                binding_profile_id: yichen_xingshi_runtime::XINGSHI_FORMAL_BINDING_PROFILE_ID
                    .to_owned(),
                expected_revision: None,
                now_unix_ms: now,
            })
            .unwrap();
    }
    let info = format!("r11-encrypted-compound-{sequence}");
    let mut snapshot: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/r11_compound_formal_information_v1.json"
    ))
    .unwrap();
    snapshot["information_id"] = json!(info);
    snapshot["idempotency_key"] = json!(info);
    snapshot["final_hash"] = json!(format!("{sequence:064x}"));
    snapshot["experience_order"] = json!(sequence);
    snapshot["content"][0]["text"] = json!(text);
    snapshot["source_proof"]["external_message_id"] = json!(info);
    snapshot["raw_evidence"]["reference"] = json!(format!("r11-compound-evidence-{sequence}"));
    let entry = FormalMemoryM01PageEntry {
        origin_m01_seq: sequence,
        information_id: info.clone(),
        final_hash: format!("{sequence:064x}"),
        journal_content_hash: format!("{:064x}", sequence + 10),
        inline_snapshot: snapshot,
    };
    validate_synthetic_final_information(&entry.inline_snapshot);
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: workspace.clone(),
            lease_id: "r11-compound-ingest".to_owned(),
            holder_id: "r11-compound-fixture".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000,
            now_unix_ms: now,
        })
        .unwrap()
        .unwrap();
    let result = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: workspace.clone(),
            write_lease_id: "r11-compound-ingest".to_owned(),
            source_cursor: sequence - 1,
            next_source_cursor: sequence,
            source_high_watermark: sequence,
            entries: vec![entry],
            ingested_at_unix_ms: now,
        })
        .unwrap();
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: workspace,
            lease_id: "r11-compound-ingest".to_owned(),
            holder_id: "r11-compound-fixture".to_owned(),
            released_at_unix_ms: now + 1,
        })
        .unwrap();
    result.canonical_memory_ids[0].clone()
}

#[test]
#[ignore = "new synthetic Windows AppHandle + real encrypted package + owned PG + native login confirmation; no model or old data"]
fn encrypted_compound_native_login_missing_segment_owner_round_trip() {
    let fixture = Fixture::new();
    let postgres = fixture.app.state::<DesktopPostgresState>();
    let workspace = fixture.scope.profile.workspace_database_key();
    let text = "\u{4e2d}\u{6587} actual encrypted T0 compound body ".repeat(12_000);
    let memory = ingest(&fixture, 1, &text);
    let (mut inspect, source_client) = postgres
        .connect_xingshi_migration_clients_for_scope(&fixture.scope)
        .unwrap();
    let capture =
        PostgresXingshiMigrationCapture::new(source_client, workspace.to_owned()).unwrap();
    let capture_dir = fixture.root.join("compound-capture");
    std::fs::create_dir(&capture_dir).unwrap();
    let private = NativeDirectory::open_trusted(&capture_dir)
        .unwrap()
        .create_private_directory("owned-materials")
        .unwrap();
    let mut artifacts = MigrationPrivateArtifacts::new(private, 134_217_728).unwrap();
    let mut materials = Vec::new();
    for relation in capture.catalog().unwrap().into_iter().filter(|relation| {
        FORMAL_MEMORY_REPAIR_RELATIONS.contains(&relation.relation_name.as_str())
    }) {
        let mut file = artifacts.create(33_554_432).unwrap();
        let now = ipc::unix_time_ms().unwrap();
        let receipt = capture
            .capture(
                &relation,
                &mut file,
                MigrationCaptureBudget {
                    maximum_bytes: 33_554_432,
                    deadline: Duration::from_secs(20),
                },
                now,
                &mut || Ok(()),
            )
            .unwrap();
        file.seal_read_only().unwrap();
        let descriptor = MaterialDescriptor {
            material_id: file.object_id().to_owned(),
            logical_name: format!("postgres-relation-{}.csv", relation.source_id),
            media_type: "text/csv".to_owned(),
            owner: "yichen.xingshi.formal".to_owned(),
            revision: receipt.sha256.clone(),
            captured_at_unix_ms: now,
            bytes: receipt.bytes,
            sha256: receipt.sha256,
        };
        file.rewind().unwrap();
        materials.push(PreparedMaterial {
            descriptor,
            reader: file,
        });
    }
    assert_eq!(materials.len(), FORMAL_MEMORY_REPAIR_RELATIONS.len());
    let mut sealed = seal_native_export(
        &fixture.app.state::<DesktopIdentityState>(),
        &fixture.scope,
        &mut artifacts,
        &mut materials,
        b"R11 synthetic encrypted compound memory; data not authority.",
        crate::xingshi_backup_reader::budget(),
        &mut || Ok(()),
    )
    .unwrap();
    let selected = fixture.root.join("compound-t0.yxingshi");
    let mut output = std::fs::File::create(&selected).unwrap();
    sealed.encrypted.rewind().unwrap();
    std::io::copy(&mut sealed.encrypted, &mut output).unwrap();
    output.flush().unwrap();
    drop(output);
    let reader = fixture.app.state::<DesktopBackupReaderState>();
    let opened = reader
        .open_path(fixture.app.handle(), fixture.scope.clone(), &selected)
        .unwrap();
    let reference = opened["reference"]["reference_id"].as_str().unwrap();
    let verified = reader
        .formal_memory_source(fixture.app.handle(), reference, workspace, &memory)
        .unwrap();
    assert_eq!(
        verified.provenance().owner_person_id,
        fixture.scope.native.owner_person_id
    );
    assert_eq!(verified.provenance().codec, "formal-memory-v5-v6-physical");
    assert_ne!(
        verified.provenance().materials[0].material_id,
        verified.provenance().materials[0].schema_sha256
    );
    let newer = ingest(
        &fixture,
        2,
        "Healthy T1 only after sealing T0 must survive repair",
    );
    let healthy_closure = postgres.xingshi_formal().unwrap()
        .inspect_formal_memory_repair(workspace, &newer).unwrap();
    assert!(healthy_closure.issues.is_empty());
    let healthy:Value=inspect.query_one("SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_records m WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&newer]).unwrap().get(0);
    let target = postgres
        .xingshi_formal()
        .unwrap()
        .formal_memory_maintenance_target(workspace, &memory)
        .unwrap();
    let segment_count:i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_payload_segments WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='record'", &[&workspace,&memory]).unwrap().get(0);
    assert!(segment_count > 1, "the owned damage must exercise a real multi-segment record");
    assert_eq!(inspect.execute("DELETE FROM yichen_xingshi.formal_memory_payload_segments WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='record' AND segment_index=0",&[&workspace,&memory]).unwrap(), 1);
    assert!(
        postgres
            .xingshi_formal()
            .unwrap()
            .formal_memory_maintenance_target(workspace, &memory)
            .is_err()
    );
    let inspection =
        fixture.dispatch(json!({"action":"memory_inspect","canonical_memory_id":memory}));
    assert!(
        inspection["issues"]
            .as_array()
            .unwrap()
            .contains(&json!("record_payload_invalid"))
    );
    let original_proposal=fixture.dispatch(json!({"action":"memory_restore_propose","reference_id":reference,"canonical_memory_id":memory,
        "expected_physical_sha256":inspection["physical_sha256"],"reason":"Repair only explicit synthetic T0 record segment damage"}));
    let repair = fixture.app.state::<DesktopRepairState>();
    reader
        .dispatch(
            fixture.app.handle(),
            &fixture.scope.native.owner_person_id,
            &fixture.scope.native.personal_workspace_id,
            json!({"action":"close","reference_id":reference}),
        )
        .unwrap();
    let opened = reader
        .open_path(fixture.app.handle(), fixture.scope.clone(), &selected)
        .unwrap();
    let reference = opened["reference"]["reference_id"].as_str().unwrap();
    let proposed=fixture.dispatch(json!({"action":"memory_restore_propose","reference_id":reference,"canonical_memory_id":memory,
        "expected_physical_sha256":inspection["physical_sha256"],"reason":"Repair only explicit synthetic T0 record segment damage"}));
    assert_eq!(
        proposed["repair_attempt_id"],
        original_proposal["repair_attempt_id"]
    );
    assert_eq!(
        proposed["candidate_sha256"],
        original_proposal["candidate_sha256"]
    );
    assert_ne!(proposed["proposal_id"], original_proposal["proposal_id"]);
    assert_eq!(
        fixture.confirm(&original_proposal, PASSWORD),
        Err("xingshi.repair.proposal_unavailable")
    );
    assert_eq!(
        fixture.confirm(&proposed, "wrong synthetic password"),
        Err("xingshi.repair.reauthentication_failed")
    );
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 0);
    let repaired = fixture.confirm(&proposed, PASSWORD).unwrap();
    assert_eq!(repaired["status"], "completed", "{repaired}");
    assert_eq!(
        repaired["receipt"]["authentication_source"]["kind"],
        "native_identity_login_v1"
    );
    assert_eq!(
        repaired["receipt"]["source"]["package_id"],
        opened["reference"]["package_id"]
    );
    assert_eq!(
        repaired["receipt"]["logical_readback_sha256"],
        verified.provenance().logical_sha256
    );
    assert_eq!(repaired["receipt"]["before_physical_sha256"], inspection["physical_sha256"]);
    let repaired_closure = postgres.xingshi_formal().unwrap()
        .inspect_formal_memory_repair(workspace, &memory).unwrap();
    assert!(repaired_closure.issues.is_empty());
    assert_eq!(repaired["receipt"]["after_physical_sha256"], repaired_closure.physical_sha256);
    assert_eq!(
        postgres
            .xingshi_formal()
            .unwrap()
            .formal_memory_maintenance_target(workspace, &memory)
            .unwrap(),
        target
    );
    let readback:Value=inspect.query_one("SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_records m WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&newer]).unwrap().get(0);
    assert_eq!(readback, healthy);
    assert_eq!(postgres.xingshi_formal().unwrap()
        .inspect_formal_memory_repair(workspace, &newer).unwrap(), healthy_closure,
        "the entire newer memory closure, not only its parent row, must survive");
    let attempt = repaired["restore_attempt_id"].as_str().unwrap();
    assert_eq!(
        fixture.dispatch(json!({"action":"memory_restore_status","repair_attempt_id":attempt}))["status"],
        "completed"
    );
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 1);
    let repeated=fixture.dispatch(json!({"action":"memory_restore_propose","reference_id":reference,"canonical_memory_id":memory,
        "expected_physical_sha256":inspection["physical_sha256"],"reason":"Repair only explicit synthetic T0 record segment damage"}));
    assert_eq!(
        repeated["status"], "completed",
        "receipt recovery must precede changed/healthy-target CAS checks"
    );
    assert_eq!(repeated["repair_attempt_id"], proposed["repair_attempt_id"]);
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 1);
    repair.with_store(|store|{store.execute("UPDATE repair_proposals SET state='unknown',receipt_json=NULL,payload_json=NULL WHERE proposal_id=?1",
        [proposed["proposal_id"].as_str().unwrap()]).unwrap();Ok(())}).unwrap();
    assert_eq!(
        fixture.confirm(&proposed, "").unwrap()["status"],
        "completed"
    );
    assert_eq!(
        repair.owner_effect_calls.load(Ordering::SeqCst),
        1,
        "unknown means status-only, not another owner effect"
    );
    std::fs::write(
        fixture.root.join("compound-receipt.json"),
        serde_json::to_vec_pretty(&repaired).unwrap(),
    )
    .unwrap();
    drop(inspect);
    drop(capture);
    postgres.shutdown();
    assert_eq!(
        reader
            .formal_memory_source(fixture.app.handle(), reference, workspace, &memory)
            .unwrap()
            .provenance(),
        verified.provenance(),
        "authenticated source assembly is independent of PostgreSQL availability"
    );
    assert!(
        repair
            .dispatch(
                fixture.app.handle(),
                &fixture.scope.native.owner_person_id,
                &fixture.scope.native.personal_workspace_id,
                json!({"action":"memory_inspect","canonical_memory_id":memory})
            )
            .is_err()
    );
    reader
        .dispatch(
            fixture.app.handle(),
            &fixture.scope.native.owner_person_id,
            &fixture.scope.native.personal_workspace_id,
            json!({"action":"close","reference_id":reference}),
        )
        .unwrap();
    drop(sealed);
    drop(materials);
    artifacts.cleanup_owned().unwrap();
}
