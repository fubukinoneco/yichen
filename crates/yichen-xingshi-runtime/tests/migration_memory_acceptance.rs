//! Original M01 receipts -> original formal owner, with an isolated synthetic database.
use std::{path::PathBuf, process::Command, time::{SystemTime, UNIX_EPOCH}};
use serde_json::{Value, json};
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{FormalMemoryM01PageEntry, FormalMemoryM01PageRequest,
    MigrationMemoryCandidate, MigrationMemorySourceBinding, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiFormalStore, ReleaseOrganizerWriteLeaseRequest,
    RuntimeBusinessGetRequest, RuntimeBusinessQueryRequest, VerifiedMigrationMemoryReplaceReauth,
    ReadingIncrementSnapshotRequest, ReadingIncrementFenceDisposition, ClaimPeriodRequest,
    FormalTaskKind, PostgresHostBusinessBundleService,
    MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE, XINGSHI_FORMAL_BINDING_PROFILE_ID, xingshi_formal_migration_set};

const WORKSPACE: &str = "synthetic-target";
const NOW: u64 = 1_800_000_000_000;
struct Cluster(PostgresProcessManager);
impl Drop for Cluster {
    fn drop(&mut self) { self.0.stop(StopReason::ApplicationShutdown).expect("stop only isolated cluster"); }
}
fn query(dataset: &str) -> RuntimeBusinessQueryRequest {
    RuntimeBusinessQueryRequest { workspace_id: WORKSPACE.into(), dataset: dataset.into(), query_text: None,
        organization_id: None, activity_scope: None, limit: 50, offset: 0,
        max_output_bytes: if dataset=="formal_memory_context" {262_144} else {40_960} }
}
fn lease(store: &PostgresXingshiFormalStore, name: &str) -> bool {
    store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest { workspace_id:WORKSPACE.into(),
        lease_id:name.into(), holder_id:"isolated-owner-test".into(), scope:OrganizerWriteScope::FormalMemory,
        lease_duration_ms:30_000, now_unix_ms:NOW }).unwrap().is_some()
}
fn release(store: &PostgresXingshiFormalStore, name: &str) {
    store.release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest { workspace_id:WORKSPACE.into(),
        lease_id:name.into(), holder_id:"isolated-owner-test".into(), released_at_unix_ms:NOW }).unwrap();
}
fn ingest(store: &PostgresXingshiFormalStore, entries: &[FormalMemoryM01PageEntry], name: &str) {
    store.ingest_formal_memory_page(FormalMemoryM01PageRequest { workspace_id:WORKSPACE.into(),
        write_lease_id:name.into(), source_cursor:entries[0].origin_m01_seq-1,
        next_source_cursor:entries.last().unwrap().origin_m01_seq, source_high_watermark:6,
        entries:entries.to_vec(), ingested_at_unix_ms:NOW }).unwrap();
}
fn reading(name: &str, generation: Option<u64>, after: u64, max_records: u32)->ReadingIncrementSnapshotRequest {
    ReadingIncrementSnapshotRequest { workspace_id:WORKSPACE.into(),fence_id:name.into(),holder_id:"isolated-reader".into(),
        lease_duration_ms:30_000,history_generation:generation,after_origin_m01_seq:after,max_records,max_output_bytes:1_048_576,now_unix_ms:NOW }
}

#[test]
#[ignore = "requires prepared YICHEN_POSTGRES_RUNTIME and YICHEN_PYTHON; synthetic source and target only"]
fn original_owner_cutover_keeps_receipts_hides_pending_history_and_activates_once() {
    let unique=SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    let root=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/i3-migration-validation")
        .join(format!("formal-owner-{}-{unique}",std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root=root.canonicalize().unwrap();
    let workspace_root=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output=Command::new(std::env::var_os("YICHEN_PYTHON").expect("prepared Python"))
        .arg(workspace_root.join("tests/fixtures/xingshi_migration_target_fixture.py"))
        .arg(root.join("m01"))
        .env("PYTHONPATH",&workspace_root).current_dir(&workspace_root).output().unwrap();
    assert!(output.status.success(),"real M01 fixture: {}",String::from_utf8_lossy(&output.stderr));
    let fixture:Value=serde_json::from_slice(&output.stdout).unwrap();
    let entries:Vec<FormalMemoryM01PageEntry>=fixture["items"].as_array().unwrap().iter().map(|item|{
        let final_info=&item["envelope"]["content"]["inline_snapshot"];
        serde_json::from_value(json!({"origin_m01_seq":item["sequence"],
            "information_id":final_info["information_id"],"final_hash":final_info["final_hash"],
            "journal_content_hash":item["content_hash"],"inline_snapshot":final_info})).unwrap()
    }).collect();
    assert_eq!(entries.len(),6);
    assert_eq!(fixture["actual_m01_completion_receipt"]["sequence"],5);
    let bindings:Vec<MigrationMemorySourceBinding>=serde_json::from_value(fixture["bindings"].clone()).unwrap();

    let runtime=PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let credential=BootstrapCredential::from_secret("7".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime,root.join("cluster")).unwrap().initialize(&credential).unwrap();
    let mut cluster=Cluster(PostgresProcessManager::new(&runtime,root.join("cluster"),credential).unwrap());
    cluster.0.start().unwrap();
    let catalog=cluster.0.database_catalog().unwrap();
    let key=WorkspaceDatabaseKey::new("7".repeat(32)).unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    let target=DatabaseTarget::workspace(&key);
    catalog.apply_migrations(&target,&xingshi_formal_migration_set().unwrap()).unwrap();
    let store=PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let mut inspect=catalog.connect(&target).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.formal_settings
        (workspace_id,enabled,timezone_name,binding_profile_id,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,false,'UTC',$2,1,$3,$3)",&[&WORKSPACE,&XINGSHI_FORMAL_BINDING_PROFILE_ID,&(NOW as i64)]).unwrap();
    assert!(lease(&store,"initial"));
    ingest(&store,&entries[..1],"initial");
    release(&store,"initial");
    let old_readback=store.formal_memory_recovery_readback(WORKSPACE,&entries[0].information_id,&entries[0].final_hash).unwrap().unwrap();
    let old=store.query_business_for_model(&query("formal_memory")).unwrap();
    let old_text=old.to_string();
    assert!(old_text.contains("old-target-memory"));
    let version=store.migration_memory_target_version(WORKSPACE).unwrap();
    let candidate=MigrationMemoryCandidate { operation_id:"a".repeat(64),package_id:"c".repeat(64),inventory_sha256:"d".repeat(64),database_workspace_id:Some(WORKSPACE.into()),
        workspace_id:WORKSPACE.into(),owner_person_id:"synthetic-local-core".into(),actor_person_id:"synthetic-formal-core".into(),
        captured_scope_sha256:"e".repeat(64),candidate_revision:1,target_history_scope:"active_generation_until_cutover".into(),
        expected_target_generation:version.generation,imported_history_sha256:fixture["imported_history_sha256"].as_str().unwrap().into(),
        expected_target_history_sha256:version.sha256.clone() };
    let authority=VerifiedMigrationMemoryReplaceReauth { receipt_id:"synthetic-native-purpose-proof".into(),
        actor_person_id:candidate.actor_person_id.clone(),proposal_id:candidate.proposal_id(),candidate_sha256:candidate.sha256().unwrap(),
        purpose:MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE.into(),credential_revision:1,issued_at_unix_ms:NOW-1,expires_at_unix_ms:NOW+60_000 };
    assert_eq!(store.prepare_migration_memory(&candidate,&authority,&candidate.captured_scope_sha256,1,2,&entries[4],NOW).unwrap(),1);
    store.stage_migration_memory_sources(&candidate,&authority,&candidate.captured_scope_sha256,1,NOW,&bindings).unwrap();
    assert!(lease(&store,"staged-ingest"));
    ingest(&store,&entries[1..3],"staged-ingest");
    assert_eq!(store.migration_memory_target_version(WORKSPACE).unwrap(),version,"normal append must not drift scope");
    assert!(store.query_business_for_model(&query("formal_memory")).unwrap().to_string().contains("ordinary-during-import"));
    assert!(!store.query_business_for_model(&query("formal_memory")).unwrap().to_string().contains("synthetic imported history"));
    assert!(store.begin_migration_memory_handover(&candidate,&authority,&candidate.captured_scope_sha256,1,NOW).is_err(),"live writer not interrupted");
    release(&store,"staged-ingest");
    let old_increment=store.read_formal_memory_increment_fenced(reading("old-reader",None,0,50)).unwrap();
    assert_eq!(old_increment.history_generation,Some(0));
    assert_eq!(old_increment.next_after_origin_m01_seq,Some(3));
    assert_eq!(old_increment.records.iter().map(|value|value["origin_m01_seq"].as_u64().unwrap()).collect::<Vec<_>>(),vec![1,3],"hidden seq2 is not a reader result");
    let old_checkpoint=serde_json::to_value(reading("old-checkpoint",old_increment.history_generation,3,50)).unwrap();
    store.begin_migration_memory_handover(&candidate,&authority,&candidate.captured_scope_sha256,1,NOW).unwrap();
    assert!(!lease(&store,"blocked-old-page"));
    assert!(store.activate_migration_memory(&candidate,NOW).is_err(),"completion absent from PG is not success");
    store.record_migration_memory_journal_commit(&candidate,&entries[4]).unwrap();
    assert!(lease(&store,"resume"));
    ingest(&store,&entries[3..],"resume");
    release(&store,"resume");
    let pending_text=store.query_business_for_model(&query("formal_memory")).unwrap().to_string();
    assert!(pending_text.contains("ordinary-during-import"));
    assert!(!pending_text.contains("Stargraph migration completed"));
    assert!(!pending_text.contains("ordinary-after-cutover"));
    let receipt=store.activate_migration_memory(&candidate,NOW).unwrap();
    assert_eq!(receipt.completion_origin_m01_seq,5);
    assert_eq!(receipt.source_count,2);
    assert_eq!(store.activate_migration_memory(&candidate,NOW+120_000).unwrap(),receipt,"recovery of real receipt needs no fresh effect");
    for dataset in ["formal_memory","formal_memory_context"] {
        let text=store.query_business_for_model(&query(dataset)).unwrap().to_string();
        assert!(!text.contains("old-target-memory") && !text.contains("ordinary-during-import"),"{dataset}: {text}");
        assert!(text.contains("synthetic imported history") && text.contains("Stargraph migration completed") && text.contains("ordinary-after-cutover"),"{dataset}: {text}");
    }
    let dialogue=store.query_business_for_model(&query("formal_memory_dialogue")).unwrap().to_string();
    assert!(!dialogue.contains("old-target-memory") && !dialogue.contains("ordinary-during-import"),"dialogue: {dialogue}");
    assert!(dialogue.contains("synthetic imported history") && dialogue.contains("ordinary-after-cutover"),"dialogue: {dialogue}");
    let restored_old:ReadingIncrementSnapshotRequest=serde_json::from_value(old_checkpoint).unwrap();
    let changed=store.read_formal_memory_increment_fenced(restored_old).unwrap();
    assert_eq!(changed.disposition,ReadingIncrementFenceDisposition::HistoryChanged);
    assert_eq!(changed.history_generation,Some(1));
    assert!(changed.records.is_empty() && changed.next_after_origin_m01_seq.is_none());
    assert_eq!(store.read_formal_memory_increment_fenced(reading("legacy-cursor",None,3,50)).unwrap().disposition,
        ReadingIncrementFenceDisposition::HistoryChanged,"legacy nonzero cursor cannot silently attach to generation1");
    let first=store.read_formal_memory_increment_fenced(reading("new-first",None,0,1)).unwrap();
    assert_eq!(first.history_generation,Some(1));
    assert_eq!(first.records[0]["origin_m01_seq"],2,"new history starts with previously hidden seq2");
    let checkpoint=serde_json::to_vec(&reading("same-generation",first.history_generation,first.next_after_origin_m01_seq.unwrap(),50)).unwrap();
    let continuation:ReadingIncrementSnapshotRequest=serde_json::from_slice(&checkpoint).unwrap();
    let restored_store=PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let continued=restored_store.read_formal_memory_increment_fenced(continuation).unwrap();
    assert_eq!(continued.history_generation,Some(1));
    assert_eq!(continued.records.iter().map(|value|value["origin_m01_seq"].as_u64().unwrap()).collect::<Vec<_>>(),vec![4,5,6]);
    assert_eq!(continued.next_after_origin_m01_seq,Some(6));
    let retained=store.formal_memory_recovery_readback(WORKSPACE,&entries[0].information_id,&entries[0].final_hash).unwrap().unwrap();
    assert_eq!(retained.origin_m01_seq,old_readback.origin_m01_seq);
    assert_eq!(retained.source_receipt_sha256,old_readback.source_receipt_sha256,"technical origin remains resolvable");
    assert!(store.get_business_chunk(&RuntimeBusinessGetRequest { workspace_id:WORKSPACE.into(),dataset:"formal_memory".into(),
        record_id:old_readback.canonical_memory_id.clone(),revision:1,byte_offset:0,max_output_bytes:4096 }).is_err(),"normal detail cannot resolve old generation");
    let generations:Vec<(i64,i64)>=inspect.query("SELECT origin_m01_seq,history_generation FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 ORDER BY origin_m01_seq",&[&WORKSPACE]).unwrap().into_iter().map(|row|(row.get(0),row.get(1))).collect();
    assert_eq!(generations,vec![(1,0),(2,1),(3,0),(4,1),(5,1),(6,1)]);
    assert!(lease(&store,"replay"));
    ingest(&store,&entries[..3],"replay");
    release(&store,"replay");
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1",&[&WORKSPACE]).unwrap().get::<_,i64>(0),6);
    let next_version=store.migration_memory_target_version(WORKSPACE).unwrap();
    inspect.execute("UPDATE yichen_xingshi.formal_memory_records SET updated_at_unix_ms=updated_at_unix_ms+1 WHERE workspace_id=$1 AND origin_m01_seq=6",&[&WORKSPACE]).unwrap();
    assert_ne!(store.migration_memory_target_version(WORKSPACE).unwrap().sha256,next_version.sha256,"maintenance changes explicit scope");
    let business=PostgresHostBusinessBundleService::new(catalog.connect(&target).unwrap());
    for (id,kind,period,start,days) in [
        ("new-daily-source",FormalTaskKind::DailyEvent,"2026-10-07","2026-10-07",1),
        ("new-weekly-source",FormalTaskKind::WeeklyJournal,"2026-W41","2026-10-05",7),
    ] {
        let start=chrono::DateTime::parse_from_rfc3339(&format!("{start}T00:00:00+00:00")).unwrap().timestamp_millis() as u64;
        let run=store.claim_period(ClaimPeriodRequest { source_selection:None,run_id:id.into(),job_id:format!("job-{id}"),workspace_id:WORKSPACE.into(),
            task_kind:kind,period_key:period.into(),trigger_kind:"manual".into(),timezone_name:"UTC".into(),window_start_unix_ms:start,
            window_end_exclusive_unix_ms:start+days*86_400_000,graph_id:"isolated-original-owner-graph".into(),graph_hash:"a".repeat(64),binding_version:1,
            prompt_bundle_hash:"b".repeat(64),output_contract_version:1,route:json!({"channel_id":"synthetic-no-provider","model_id":"synthetic-no-provider","generation":1}),
            supersession_kind:None,supersedes_run_id:None,source_fingerprint_sha256:None,now_unix_ms:NOW }).unwrap().run;
        let bundle=business.freeze_formal_memory_source_bundle(&run.run_id).unwrap();
        let sequences=bundle.organizer_input_manifest.members.iter().filter_map(|member|member.origin_m01_seq).collect::<Vec<_>>();
        assert_eq!(sequences,vec![2,4,5,6],"{kind:?} original source selector excludes old generation");
    }
}
