use super::*;

// These are original-store contracts in the owned App database, not accepted
// tasks or model authority. The later export/import exercises that real chain.
pub(super) fn prove_native_import_artifact_boundary(host: &NativeApp, root: &std::path::Path) {
    let (client, mut inspect) = host.app.state::<DesktopPostgresState>()
        .connect_xingshi_migration_clients_for_scope(&host.scope).unwrap();
    let ledger = PostgresXingshiMigrationStore::new(client);
    let mut registry = MigrationOperationRegistry::default();
    let mut reserve = |label: &str, kind: &'static str| {
        let request = registry.register_kind(label, current_scope(host.app.handle(), &host.scope).unwrap(),
            default_budget(), ipc::unix_time_ms().unwrap(), kind).unwrap();
        let operation = MigrationLedgerOperation {
            operation_id:request.operation_id.clone(), workspace_id:host.scope.native.personal_workspace_id.clone(),
            owner_id:host.scope.native.owner_person_id.clone(), principal_id:host.scope.native.native_principal_id.clone(),
            device_id:host.scope.native.device_id.clone(), click_key:label.to_owned(), captured_scope_sha256:request.captured_scope_sha256.clone(),
            request:serde_json::to_value(&request).unwrap(), phase:"registered".into(), revision:1, run_id:None,
            state:json!({"fixture_contract_only":true}), error_code:None, created_at_unix_ms:request.created_at_unix_ms,
            expires_at_unix_ms:request.expires_at_unix_ms, updated_at_unix_ms:request.created_at_unix_ms,
        };
        ledger.reserve(&operation).unwrap()
    };
    let pending = |operation: &MigrationLedgerOperation, role: &str| MigrationLedgerArtifact {
        operation_id:operation.operation_id.clone(), artifact_id:random_id().unwrap(), role:role.into(),
        entity:json!({"creation_intent":true}), descriptor:json!({"fixture_contract_only":true}),
        status:"pending".into(), bytes:0, sha256:None,
    };
    let sealed = |artifact: &MigrationLedgerArtifact| MigrationLedgerArtifact {
        status:"sealed".into(), bytes:0, sha256:Some(hex::encode(Sha256::digest([]))), ..artifact.clone()
    };
    let import = reserve("i3-ledger-import", "import");
    let mut material = pending(&import, "material");
    ledger.record_artifact(&import.captured_scope_sha256, &material).unwrap();
    assert_eq!(ledger.record_artifact(&"0".repeat(64), &pending(&import, "material")), Err("xingshi.migration.scope_changed"));
    for role in ["guide", "archive", "encrypted_package"] {
        assert_eq!(ledger.record_artifact(&import.captured_scope_sha256, &pending(&import, role)), Err("xingshi.migration.stage_changed"));
    }
    let private = NativeDirectory::open_trusted(root).unwrap().create_private_directory("i3-ledger-contract").unwrap();
    let actual = private.create_private_staging("actual-empty-material.bin", 1).unwrap();
    let (volume, file_id) = actual.original_identity().id128_parts().unwrap();
    let entity = json!({"volume":volume,"file_id":hex::encode(file_id)});
    ledger.bind_artifact_entity(&import.captured_scope_sha256, &import.operation_id, &material.artifact_id, "material", &entity).unwrap();
    material.entity = entity.clone();
    assert_eq!(ledger.seal_artifact(&"0".repeat(64), &sealed(&material)), Err("xingshi.migration.artifact_changed"));
    ledger.seal_artifact(&import.captured_scope_sha256, &sealed(&material)).unwrap();

    let export = reserve("i3-ledger-export", "export");
    assert_eq!(ledger.record_artifact(&export.captured_scope_sha256, &pending(&export, "material")), Err("xingshi.migration.stage_changed"));
    for (label, kind) in [("i3-ledger-missing-kind", None), ("i3-ledger-unknown-kind", Some("custom"))] {
        let malformed = reserve(label, "import");
        let mut request = malformed.request.clone();
        if let Some(kind) = kind { request["kind"] = json!(kind); } else { request.as_object_mut().unwrap().remove("kind"); }
        inspect.execute("UPDATE yichen_xingshi_migration.operations SET request_json=$2 WHERE operation_id=$1", &[&malformed.operation_id, &request]).unwrap();
        assert_eq!(ledger.record_artifact(&malformed.captured_scope_sha256, &pending(&malformed, "material")), Err("xingshi.migration.stage_changed"));
    }
    let bound = reserve("i3-ledger-bound-registered", "import");
    let bound_material = pending(&bound, "material");
    ledger.record_artifact(&bound.captured_scope_sha256, &bound_material).unwrap();
    inspect.execute("UPDATE yichen_xingshi_migration.operations SET run_id='synthetic-contract-not-an-accepted-run' WHERE operation_id=$1", &[&bound.operation_id]).unwrap();
    assert_eq!(ledger.record_artifact(&bound.captured_scope_sha256, &pending(&bound, "material")), Err("xingshi.migration.stage_changed"));
    assert_eq!(ledger.seal_artifact(&bound.captured_scope_sha256, &sealed(&bound_material)), Err("xingshi.migration.artifact_changed"));

    let changed = reserve("i3-ledger-bind-after-phase", "import");
    let intent = pending(&changed, "material");
    ledger.record_artifact(&changed.captured_scope_sha256, &intent).unwrap();
    ledger.mark_uncertain(&changed.operation_id, &changed.captured_scope_sha256, 1,
        "xingshi.migration.fixture_contract_phase", ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(ledger.record_artifact(&changed.captured_scope_sha256, &pending(&changed, "material")), Err("xingshi.migration.stage_changed"));
    ledger.bind_artifact_entity(&changed.captured_scope_sha256, &changed.operation_id, &intent.artifact_id, "material", &entity).unwrap();
    ledger.bind_artifact_entity(&changed.captured_scope_sha256, &changed.operation_id, &intent.artifact_id, "material", &entity).unwrap();
    let different = private.create_private_staging("different-empty-material.bin", 1).unwrap();
    let (other_volume, other_id) = different.original_identity().id128_parts().unwrap();
    let other_entity = json!({"volume":other_volume,"file_id":hex::encode(other_id)});
    assert_eq!(ledger.bind_artifact_entity(&changed.captured_scope_sha256, &changed.operation_id, &intent.artifact_id, "material", &other_entity), Err("xingshi.migration.artifact_changed"));
    assert_eq!(ledger.bind_artifact_entity(&changed.captured_scope_sha256, &changed.operation_id, &random_id().unwrap(), "material", &entity), Err("xingshi.migration.artifact_changed"));
    assert_eq!(ledger.bind_artifact_entity(&"0".repeat(64), &changed.operation_id, &intent.artifact_id, "material", &entity), Err("xingshi.migration.artifact_changed"));
    let mut bound_intent = intent;
    bound_intent.entity = entity;
    assert_eq!(ledger.seal_artifact(&changed.captured_scope_sha256, &sealed(&bound_intent)), Err("xingshi.migration.artifact_changed"));

    let normal = reserve("i3-ledger-original-drafting", "export");
    ledger.advance(&normal.operation_id, &normal.captured_scope_sha256, 1, "drafting",
        Some("synthetic-contract-not-an-accepted-run"), &normal.state, ipc::unix_time_ms().unwrap()).unwrap();
    for role in ["material", "guide", "archive", "encrypted_package"] {
        let artifact = pending(&normal, role);
        ledger.record_artifact(&normal.captured_scope_sha256, &artifact).unwrap();
        ledger.seal_artifact(&normal.captured_scope_sha256, &sealed(&artifact)).unwrap();
    }
    let phase_contract = reserve("i3-ledger-phase-snapshot", "import");
    let live = registry.operations.get_mut(&phase_contract.operation_id).unwrap();
    let contract_run = "synthetic-contract-not-an-accepted-run";
    live.bind_run(contract_run, &current_scope(host.app.handle(), &host.scope).unwrap(), ipc::unix_time_ms().unwrap()).unwrap();
    let mut revision = ledger.advance(&phase_contract.operation_id, &phase_contract.captured_scope_sha256, 1,
        "drafting", Some(contract_run), &json!({"imported":{"candidate":{}}}), ipc::unix_time_ms().unwrap()).unwrap();
    let requested = ["xingshi.migration.prepare_memory", "xingshi.migration.write_material", "xingshi.migration.read_material", "xingshi.migration.status"];
    // Each disagreement uses one original SELECT, not a per-definition lookup.
    for durable_candidate in [true, false] {
        if !durable_candidate {
            revision = ledger.advance(&phase_contract.operation_id, &phase_contract.captured_scope_sha256, revision,
                "drafting", Some(contract_run), &json!({"imported":{"candidate":null}}), ipc::unix_time_ms().unwrap()).unwrap();
            live.phase = MigrationOperationPhase::AwaitingConfirmation;
        }
        let mut operation_reads = 0;
        let snapshot = {
            operation_reads += 1;
            ledger.operation(&phase_contract.operation_id, &host.scope.native.personal_workspace_id, &host.scope.native.owner_person_id,
                &host.scope.native.native_principal_id, &host.scope.native.device_id).unwrap().unwrap()
        };
        let allowed = super::super::authorization::qualify_snapshot(&requested, &snapshot, live, contract_run, ipc::unix_time_ms().unwrap()).unwrap();
        assert_eq!(allowed, ["xingshi.migration.read_material", "xingshi.migration.status"]);
        assert_eq!(operation_reads, 1);
        println!("I3 fixture stage=conservative_phase_contract persistent_candidate={durable_candidate} operation_reads={operation_reads} utc_ms={}", ipc::unix_time_ms().unwrap());
    }
    assert_eq!(revision, 3);
    println!("I3 fixture stage=original_artifact_admission_contracts_pass utc_ms={}", ipc::unix_time_ms().unwrap());
}
