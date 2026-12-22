impl Fixture {
    fn inspect_legacy(&self) -> Result<()> {
        self.store.inspect_guarded(
            &self.scope,
            &migration::tests::LocalFiles::unlimited(),
            || Ok(()),
            || Ok(()),
        )
    }

    fn database_path(&self) -> PathBuf {
        self.root
            .join(&self.scope.owner_person_id)
            .join("modules/notebook")
            .join(&self.scope.workspace_id)
            .join("notebook.sqlite3")
    }

    fn office_request(
        &self,
        kind: &str,
        operation: &str,
        expected: Option<u64>,
    ) -> NotebookCommitRequest {
        let id = format!("{kind}-a");
        let title = format!("Nonempty {kind}");
        let (engine, model, assets) = if kind == "workbook" {
            (
                json!({"id":"univer.sheets","version":"1.2.0","snapshotVersion":1}),
                json!({"id":id,"name":title,"sheetOrder":["sheet-a","sheet-b"],"sheets":{
                    "sheet-a":{"id":"sheet-a","name":"Data","rowCount":100,"columnCount":12,"cellData":{"0":{"0":{"v":"persisted value","t":1},"1":{"v":12,"t":2}},"1":{"0":{"f":"=B1*2","v":24,"t":2}}}},
                    "sheet-b":{"id":"sheet-b","name":"Totals","rowCount":100,"columnCount":12,"cellData":{"0":{"0":{"f":"=Data!B1+1","v":13,"t":2}}}}
                }}),
                json!([]),
            )
        } else {
            let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7YHaQAAAAASUVORK5CYII=";
            let length = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)
                .unwrap()
                .len();
            (
                json!({"id":"yichen.finite-deck","version":"1.0.0","snapshotVersion":1}),
                json!({"width":1280,"height":720,"pages":[{"id":"page-a","name":"First page","background":"#ffffff","notes":"persisted speaker notes","elements":[
                    {"id":"text-a","type":"text","x":48,"y":48,"width":500,"height":80,"rotation":0,"opacity":1,"text":"Editable persisted text","fontFamily":"Arial","fontSize":32,"color":"#112233","bold":true,"italic":false,"underline":false,"align":"left","verticalAlign":"top"},
                    {"id":"shape-a","type":"shape","x":48,"y":180,"width":250,"height":160,"rotation":10,"opacity":0.8,"shape":"rectangle","fill":"#008877","stroke":"#004433","strokeWidth":2},
                    {"id":"image-a","type":"image","x":640,"y":180,"width":200,"height":200,"rotation":0,"opacity":1,"assetId":"asset-a","fit":"contain"}
                ]}]}),
                json!([{"id":"asset-a","mime":"image/png","dataBase64":data,"byteLength":length}]),
            )
        };
        NotebookCommitRequest {
            scope_token: self.token.clone(),
            operation_id: operation.into(),
            document_id: id.clone(),
            expected_revision: expected,
            document: json!({"recordVersion":1,"kind":kind,"id":id,"title":title,"revision":expected.unwrap_or(0),"updatedAt":"","nativeDocument":{
                "format":"yichen.office","formatVersion":1,"kind":kind,"id":id,"title":title,"assets":assets,"engine":engine,"model":model
            }}),
            draft_id: None,
            draft_generation: None,
        }
    }

    fn seed_v1(&self) -> (NotebookCommitRequest, Vec<String>) {
        let path = self.database_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let connection = Connection::open(path).unwrap();
        connection.execute_batch(
            "CREATE TABLE owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),person TEXT NOT NULL,workspace TEXT NOT NULL,version INTEGER NOT NULL);
             CREATE TABLE documents(id TEXT PRIMARY KEY,title TEXT NOT NULL,kind TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),updated_at TEXT NOT NULL,payload TEXT NOT NULL);
             CREATE TABLE operations(id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,result TEXT NOT NULL);
             CREATE TABLE templates(id TEXT PRIMARY KEY,revision INTEGER NOT NULL CHECK(revision>0),payload TEXT NOT NULL);
             CREATE TABLE checkpoints(draft_id TEXT PRIMARY KEY,instance_id TEXT NOT NULL,document_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),base_revision INTEGER,generation INTEGER NOT NULL,payload TEXT NOT NULL);
             CREATE INDEX checkpoints_instance ON checkpoints(instance_id);"
        ).unwrap();
        connection
            .execute(
                "INSERT INTO owner VALUES(1,?1,?2,1)",
                params![self.scope.owner_person_id, self.scope.workspace_id],
            )
            .unwrap();
        let request = self.request("legacy-operation", None);
        let mut saved = request.document.clone();
        saved["revision"] = json!(1);
        saved["updatedAt"] = json!("2026-10-26T00:00:00.000Z");
        let document = format!("  {}\n", serde_json::to_string(&saved).unwrap());
        let template = " {\"id\":\"template-a\",\"name\":\"Existing template\",\"content\":{\"main\":[{\"value\":\"retain me\"}]},\"future\":{\"bytes\":true}} ".to_string();
        let operation = format!(
            "\n{} ",
            serde_json::to_string(&NotebookCommitResult {
                document: saved,
                receipt: NotebookCommitReceipt {
                    operation_id: request.operation_id.clone(),
                    document_id: request.document_id.clone(),
                    revision: 1,
                    updated_at: "2026-10-26T00:00:00.000Z".into(),
                }
            })
            .unwrap()
        );
        let draft = format!("\n{}  ", serde_json::to_string(&request.document).unwrap());
        connection
            .execute(
                "INSERT INTO documents VALUES(?1,'A','paged',1,'2026-10-26T00:00:00.000Z',?2)",
                params![request.document_id, document],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO templates VALUES('template-a',3,?1)",
                [&template],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO operations VALUES(?1,?2,?3)",
                params![
                    request.operation_id,
                    fingerprint(&request).unwrap(),
                    operation
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO checkpoints VALUES('legacy-draft','instance-a',?1,2,NULL,4,?2)",
                params![request.document_id, draft],
            )
            .unwrap();
        (request, vec![document, template, operation, draft])
    }
}

fn office_checkpoint(
    fixture: &Fixture,
    request: &NotebookCommitRequest,
    generation: u64,
) -> NotebookCheckpointPutRequest {
    NotebookCheckpointPutRequest {
        scope_token: fixture.token.clone(),
        instance_id: "office-instance".into(),
        draft_id: "office-draft".into(),
        document_id: request.document_id.clone(),
        expected_checkpoint_revision: None,
        base_revision: request.expected_revision,
        generation,
        document: request.document.clone(),
        recovery_intent: Some(NotebookRecoveryIntent {
            version: 1,
            operation_id: request.operation_id.clone(),
            document_id: request.document_id.clone(),
            expected_revision: request.expected_revision,
            document: request.document.clone(),
            draft_id: "office-draft".into(),
            generation,
        }),
    }
}

#[test]
fn office_workbook_and_deck_reopen_with_native_content_cas_and_durable_receipts() {
    let fixture = Fixture::new();
    for kind in ["workbook", "deck"] {
        let request = fixture.office_request(kind, &format!("create-{kind}"), None);
        let saved = fixture
            .store
            .commit(&fixture.scope, request.clone(), 1_700_000_000_000)
            .unwrap();
        assert_eq!(
            saved.document["nativeDocument"],
            request.document["nativeDocument"]
        );
        assert_eq!(saved.document["recordVersion"], 1);
        assert_eq!(saved.receipt.revision, 1);
        let reopened = NotebookStore::new(fixture.root.clone()).unwrap();
        assert_eq!(
            reopened
                .get(&fixture.scope, &request.document_id)
                .unwrap()
                .unwrap(),
            saved.document
        );
        let lost_response = reopened
            .operation(&fixture.scope, &request.operation_id)
            .unwrap()
            .unwrap();
        assert_eq!(lost_response["document"], saved.document);
        assert_eq!(
            reopened
                .commit(&fixture.scope, request.clone(), 2)
                .unwrap()
                .document,
            saved.document
        );
        let mut changed = request.clone();
        changed.document["title"] = json!("Changed request");
        changed.document["nativeDocument"]["title"] = json!("Changed request");
        assert_eq!(
            reopened
                .commit(&fixture.scope, changed, 3)
                .unwrap_err()
                .code,
            "notebook.operation_mismatch"
        );
        assert_eq!(
            reopened
                .commit(
                    &fixture.scope,
                    fixture.office_request(kind, &format!("conflict-{kind}"), None),
                    3
                )
                .unwrap_err()
                .code,
            "notebook.revision_conflict"
        );
        let updated = reopened
            .commit(
                &fixture.scope,
                fixture.office_request(kind, &format!("update-{kind}"), Some(1)),
                4,
            )
            .unwrap();
        assert_eq!(updated.receipt.revision, 2);
        assert_eq!(
            reopened
                .operation(&fixture.scope, &request.operation_id)
                .unwrap()
                .unwrap(),
            lost_response
        );
    }
    let listed = fixture.store.list(&fixture.scope, None, 10).unwrap();
    assert_eq!(
        listed
            .documents
            .iter()
            .map(|document| document.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["deck", "workbook"]
    );
}

#[test]
fn office_pending_request_is_immutable_and_older_save_cannot_clear_newer_draft() {
    let fixture = Fixture::new();
    let mut save = fixture.office_request("workbook", "pending-original", None);
    save.draft_id = Some("office-draft".into());
    save.draft_generation = Some(2);
    let mut checkpoint = office_checkpoint(&fixture, &save, 2);
    fixture
        .store
        .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
        .unwrap();
    checkpoint.expected_checkpoint_revision = Some(1);
    checkpoint.generation = 3;
    checkpoint.document["title"] = json!("Newer unsaved draft");
    checkpoint.document["nativeDocument"]["title"] = json!("Newer unsaved draft");
    fixture
        .store
        .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
        .unwrap();
    let mut mutated = checkpoint.clone();
    mutated.expected_checkpoint_revision = Some(2);
    mutated.recovery_intent.as_mut().unwrap().document = mutated.document.clone();
    assert_eq!(
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, mutated, || Ok(()))
            .unwrap_err()
            .code,
        "notebook.operation_mismatch"
    );
    let recovered = NotebookStore::new(fixture.root.clone())
        .unwrap()
        .checkpoints(&fixture.scope, "office-instance")
        .unwrap()
        .remove(0);
    let intent = recovered.recovery_intent.unwrap();
    assert_eq!(
        intent.document, save.document,
        "pending save is not reconstructed from generation 3"
    );
    let recovered_save = NotebookCommitRequest {
        scope_token: fixture.token.clone(),
        operation_id: intent.operation_id,
        document_id: intent.document_id,
        expected_revision: intent.expected_revision,
        document: intent.document,
        draft_id: Some(intent.draft_id),
        draft_generation: Some(intent.generation),
    };
    fixture
        .store
        .commit(&fixture.scope, recovered_save, 1)
        .unwrap();
    assert_eq!(
        fixture
            .store
            .checkpoints(&fixture.scope, "office-instance")
            .unwrap()[0]
            .generation,
        3
    );
    let mut clear = NotebookCheckpointClearRequest {
        scope_token: fixture.token.clone(),
        operation_id: save.operation_id.clone(),
        instance_id: "office-instance".into(),
        draft_id: "office-draft".into(),
        document_id: save.document_id,
        expected_checkpoint_revision: 1,
        through_generation: 2,
    };
    assert!(
        !fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Ok(()))
            .unwrap()
            .cleared
    );
    clear.expected_checkpoint_revision = 2;
    assert!(
        !fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Ok(()))
            .unwrap()
            .cleared
    );
    checkpoint.expected_checkpoint_revision = Some(2);
    checkpoint.base_revision = Some(1);
    checkpoint.recovery_intent = None;
    fixture
        .store
        .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
        .unwrap();
    clear.through_generation = 3;
    assert!(
        !fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Ok(()))
            .unwrap()
            .cleared
    );
    clear.expected_checkpoint_revision = 3;
    assert!(
        !fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Ok(()))
            .unwrap()
            .cleared,
        "confirmed save of generation 2 is not permission to discard generation 3"
    );
    let mut next_save = fixture.office_request("workbook", "save-newer-generation", Some(1));
    next_save.document = checkpoint.document;
    next_save.document["revision"] = json!(1);
    next_save.draft_id = Some("office-draft".into());
    next_save.draft_generation = Some(3);
    let mut late = office_checkpoint(&fixture, &next_save, 3);
    late.expected_checkpoint_revision = Some(3);
    fixture
        .store
        .checkpoint_guarded(&fixture.scope, late.clone(), || Ok(()))
        .unwrap();
    fixture
        .store
        .commit(&fixture.scope, next_save.clone(), 2)
        .unwrap();
    // A delayed checkpoint can arrive after the same save already committed.
    late.expected_checkpoint_revision = None;
    fixture
        .store
        .checkpoint_guarded(&fixture.scope, late, || Ok(()))
        .unwrap();
    clear.operation_id = next_save.operation_id;
    clear.expected_checkpoint_revision = 1;
    assert_eq!(
        fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Err::<(), _>(
                NotebookError::new("identity.changed")
            ))
            .unwrap_err()
            .code,
        "identity.changed"
    );
    assert_eq!(
        fixture
            .store
            .checkpoints(&fixture.scope, "office-instance")
            .unwrap()
            .len(),
        1
    );
    assert!(
        fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear, || Ok(()))
            .unwrap()
            .cleared
    );
}

#[test]
fn office_unacknowledged_admission_rolls_back_record_receipt_and_draft_clear_together() {
    let fixture = Fixture::new();
    let original = fixture
        .store
        .commit(
            &fixture.scope,
            fixture.office_request("deck", "create-deck", None),
            1,
        )
        .unwrap();
    let mut save = fixture.office_request("deck", "pending-deck", Some(1));
    save.draft_id = Some("office-draft".into());
    save.draft_generation = Some(5);
    fixture
        .store
        .checkpoint_guarded(
            &fixture.scope,
            office_checkpoint(&fixture, &save, 5),
            || Ok(()),
        )
        .unwrap();
    assert_eq!(
        fixture
            .store
            .commit_guarded(&fixture.scope, save.clone(), 2, || Err::<(), _>(
                NotebookError::new("identity.changed")
            ))
            .unwrap_err()
            .code,
        "identity.changed"
    );
    assert_eq!(
        fixture
            .store
            .get(&fixture.scope, &save.document_id)
            .unwrap()
            .unwrap(),
        original.document
    );
    assert!(
        fixture
            .store
            .operation(&fixture.scope, &save.operation_id)
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .store
            .checkpoints(&fixture.scope, "office-instance")
            .unwrap()[0]
            .recovery_intent
            .is_some()
    );
    fixture.store.commit(&fixture.scope, save, 3).unwrap();
    assert!(
        fixture
            .store
            .checkpoints(&fixture.scope, "office-instance")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn v1_to_v3_migration_preserves_nonempty_payload_and_receipt_bytes() {
    let fixture = Fixture::new();
    let (legacy, bytes) = fixture.seed_v1();
    fixture.inspect_legacy().unwrap();
    let connection = Connection::open(fixture.database_path()).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT version FROM owner", [], |row| row.get::<_, u16>(0))
            .unwrap(),
        3
    );
    for (query, expected) in [
        "SELECT payload FROM documents_v3",
        "SELECT payload FROM templates_v3",
        "SELECT result FROM operations_v3",
        "SELECT payload FROM checkpoints_v3",
    ]
    .into_iter()
    .zip(bytes)
    {
        assert_eq!(
            connection
                .query_row(query, [], |row| row.get::<_, String>(0))
                .unwrap(),
            expected
        );
    }
    assert!(
        connection
            .query_row("SELECT recovery_intent FROM checkpoints_v3", [], |row| {
                row.get::<_, Option<String>>(0)
            })
            .unwrap()
            .is_none()
    );
    drop(connection);
    assert_eq!(
        fixture
            .store
            .commit(&fixture.scope, legacy.clone(), 9)
            .unwrap()
            .receipt
            .revision,
        1
    );
    assert_eq!(
        fixture.store.templates(&fixture.scope).unwrap()[0].revision,
        3
    );
    assert_eq!(
        fixture
            .store
            .checkpoints(&fixture.scope, "instance-a")
            .unwrap()[0]
            .generation,
        4
    );
    fixture
        .store
        .commit(
            &fixture.scope,
            fixture.office_request("workbook", "post-migration", None),
            10,
        )
        .unwrap();
    assert_eq!(
        fixture
            .store
            .get(&fixture.scope, &legacy.document_id)
            .unwrap()
            .unwrap()["future"]["raw"],
        "preserved"
    );
}

#[test]
fn migrated_packed_office_receipt_can_confirm_original_v2_recovery_intent() {
    let fixture = Fixture::new();
    fixture.seed_v1();
    let mut request = fixture.office_request("deck", "legacy-office-save", None);
    request.document["nativeDocument"]["model"]["pages"][0]["notes"] =
        json!("Notes:".repeat(14_000));
    request.draft_id = Some("office-draft".into());
    request.draft_generation = Some(2);
    let checkpoint = office_checkpoint(&fixture, &request, 2);
    let intent = checkpoint.recovery_intent.unwrap();
    let raw_intent = format!("\n{}  ", serde_json::to_string(&intent).unwrap());
    let mut saved = request.document.clone();
    saved["revision"] = json!(1);
    let date = "2026-12-20T06:00:00.000Z";
    saved["updatedAt"] = json!(date);
    let old_operation = json!({"document":saved,"receipt":{"operation_id":request.operation_id,
        "document_id":request.document_id,"revision":1,"updated_at":date}});
    let db = Connection::open(fixture.database_path()).unwrap();
    db.execute_batch(
        "ALTER TABLE checkpoints ADD COLUMN recovery_intent TEXT; UPDATE owner SET version=2;",
    )
    .unwrap();
    db.execute(
        "INSERT INTO documents VALUES(?1,?2,'deck',1,?3,?4)",
        params![
            request.document_id,
            saved["title"].as_str(),
            date,
            saved.to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO operations VALUES(?1,?2,?3)",
        params![
            request.operation_id,
            commit_fingerprint(&request).unwrap(),
            old_operation.to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO checkpoints VALUES(?1,?2,?3,1,NULL,2,?4,?5)",
        params![
            checkpoint.draft_id,
            checkpoint.instance_id,
            request.document_id,
            request.document.to_string(),
            raw_intent
        ],
    )
    .unwrap();
    drop(db);

    fixture.inspect_legacy().unwrap();
    let actual = fixture
        .store
        .checkpoints(&fixture.scope, "office-instance")
        .unwrap();
    assert_eq!(
        actual[0].recovery_intent.as_ref().unwrap().document,
        intent.document
    );
    let db = Connection::open(fixture.database_path()).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT recovery_intent FROM checkpoints_v3 WHERE draft_id='office-draft'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        raw_intent
    );
    assert_eq!(
        db.query_row(
            "SELECT typeof(result) FROM operations_v3 WHERE id='legacy-office-save'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "blob"
    );
    drop(db);
    request.scope_token.auth_epoch = "after-reauth".into();
    let replay = fixture
        .store
        .commit(&fixture.scope, request.clone(), 99)
        .unwrap();
    assert_eq!(serde_json::to_value(replay).unwrap(), old_operation);
    let clear = NotebookCheckpointClearRequest {
        scope_token: request.scope_token,
        operation_id: request.operation_id,
        instance_id: "office-instance".into(),
        draft_id: "office-draft".into(),
        document_id: request.document_id,
        expected_checkpoint_revision: 1,
        through_generation: 2,
    };
    assert!(
        fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear, || Ok(()))
            .unwrap()
            .cleared
    );
    assert!(
        fixture
            .store
            .checkpoints(&fixture.scope, "office-instance")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn unexpected_legacy_trigger_blocks_upgrade_without_writes_and_can_retry_after_review() {
    let fixture = Fixture::new();
    fixture.seed_v1();
    let connection = Connection::open(fixture.database_path()).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_upgrade BEFORE UPDATE OF version ON owner BEGIN SELECT RAISE(ABORT,'injected migration failure'); END;").unwrap();
    drop(connection);
    let before = fs::read(fixture.database_path()).unwrap();
    assert_eq!(
        fixture.inspect_legacy().unwrap_err().code,
        "notebook.store_corrupt"
    );
    assert_eq!(fs::read(fixture.database_path()).unwrap(), before);
    let connection = Connection::open(fixture.database_path()).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT version FROM owner", [], |row| row.get::<_, u16>(0))
            .unwrap(),
        1
    );
    assert_eq!(connection.query_row("SELECT count(*) FROM pragma_table_info('checkpoints') WHERE name='recovery_intent'",[],|row|row.get::<_,u32>(0)).unwrap(),0);
    connection
        .execute_batch("DROP TRIGGER fail_upgrade;")
        .unwrap();
    drop(connection);
    fixture.inspect_legacy().unwrap();
    assert!(
        fixture
            .store
            .get(&fixture.scope, "document-a")
            .unwrap()
            .is_some()
    );
}

#[test]
fn unknown_native_version_blocks_v1_upgrade_without_ddl_or_file_changes() {
    let fixture = Fixture::new();
    fixture.seed_v1();
    let mut request = fixture.office_request("workbook", "future", None);
    request.document["nativeDocument"]["formatVersion"] = json!(99);
    let connection = Connection::open(fixture.database_path()).unwrap();
    connection
        .execute(
            "INSERT INTO documents VALUES(?1,'Future','workbook',1,'',?2)",
            params![
                request.document_id,
                serde_json::to_string(&request.document).unwrap()
            ],
        )
        .unwrap();
    drop(connection);
    let before = fs::read(fixture.database_path()).unwrap();
    assert_eq!(
        fixture.inspect_legacy().unwrap_err().code,
        "notebook.office_version_unsupported"
    );
    assert_eq!(fs::read(fixture.database_path()).unwrap(), before);
    assert_eq!(
        fs::read_dir(fixture.database_path().parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn future_office_target_is_not_overwritten_or_removed_by_commit_checkpoint_or_clear() {
    let fixture = Fixture::new();
    let mut save = fixture.office_request("workbook", "known-create", None);
    fixture
        .store
        .checkpoint_guarded(
            &fixture.scope,
            office_checkpoint(&fixture, &save, 2),
            || Ok(()),
        )
        .unwrap();
    fixture
        .store
        .commit(&fixture.scope, save.clone(), 1)
        .unwrap();
    let mut unknown = fixture
        .store
        .get(&fixture.scope, &save.document_id)
        .unwrap()
        .unwrap();
    unknown["recordVersion"] = json!(2);
    let unknown = serde_json::to_string(&unknown).unwrap();
    let connection = Connection::open(fixture.database_path()).unwrap();
    connection
        .execute("UPDATE documents_v3 SET payload=?1", [&unknown])
        .unwrap();
    drop(connection);
    save.operation_id = "must-not-overwrite".into();
    save.expected_revision = Some(1);
    assert_eq!(
        fixture
            .store
            .get(&fixture.scope, &save.document_id)
            .unwrap_err()
            .code,
        "notebook.office_version_unsupported"
    );
    assert_eq!(
        fixture
            .store
            .commit(&fixture.scope, save.clone(), 2)
            .unwrap_err()
            .code,
        "notebook.office_version_unsupported"
    );
    assert_eq!(
        fixture
            .store
            .checkpoint_guarded(
                &fixture.scope,
                office_checkpoint(&fixture, &save, 3),
                || Ok(())
            )
            .unwrap_err()
            .code,
        "notebook.office_version_unsupported"
    );
    let clear = NotebookCheckpointClearRequest {
        scope_token: fixture.token.clone(),
        operation_id: "known-create".into(),
        instance_id: "office-instance".into(),
        draft_id: "office-draft".into(),
        document_id: save.document_id,
        expected_checkpoint_revision: 1,
        through_generation: 2,
    };
    assert_eq!(
        fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear, || Ok(()))
            .unwrap_err()
            .code,
        "notebook.office_version_unsupported"
    );
    let connection = Connection::open(fixture.database_path()).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT payload FROM documents_v3", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        unknown
    );
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM checkpoints_v3", [], |row| row
                .get::<_, u32>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM operations_v3", [], |row| row
                .get::<_, u32>(0))
            .unwrap(),
        1
    );
}

#[test]
fn office_profile_rejects_unknown_engine_external_formulas_assets_and_identity() {
    let fixture = Fixture::new();
    let original = fixture.office_request("workbook", "invalid", None);
    for (path, value, code) in [
        (
            "/recordVersion",
            json!(2),
            "notebook.office_version_unsupported",
        ),
        (
            "/nativeDocument/formatVersion",
            json!(2),
            "notebook.office_version_unsupported",
        ),
        (
            "/nativeDocument/engine/version",
            json!("2.0.0"),
            "notebook.office_engine_unsupported",
        ),
        (
            "/nativeDocument/id",
            json!("another-owner-document"),
            "notebook.invalid_input",
        ),
        (
            "/nativeDocument/model/sheets/sheet-a/cellData/1/0/f",
            json!("=WEBSERVICE(\"https://example.invalid\")"),
            "notebook.office_feature_unsupported",
        ),
        (
            "/nativeDocument/model/sheets/sheet-a/cellData/1/0/f",
            json!("='[external.xlsx]Sheet1'!A1"),
            "notebook.office_feature_unsupported",
        ),
        (
            "/nativeDocument/model/sheetOrder",
            json!(["sheet-a", "sheet-a"]),
            "notebook.invalid_input",
        ),
    ] {
        let mut request = original.clone();
        *request.document.pointer_mut(path).unwrap() = value;
        assert_eq!(
            fixture
                .store
                .commit(&fixture.scope, request, 1)
                .unwrap_err()
                .code,
            code,
            "{path}"
        );
    }
    let mut deck = fixture.office_request("deck", "bad-image", None);
    deck.document["nativeDocument"]["assets"][0]["mime"] = json!("image/jpeg");
    assert_eq!(
        fixture
            .store
            .commit(&fixture.scope, deck, 1)
            .unwrap_err()
            .code,
        "notebook.invalid_input"
    );
    assert!(
        !fixture.database_path().exists(),
        "invalid new requests must not create a store"
    );
    let mut safe = original;
    safe.document["nativeDocument"]["model"]["sheets"]["sheet-a"]["cellData"]["1"]["0"]["f"] =
        json!("=IF(1=1,\"WEBSERVICE([inert text])\",\"safe\")");
    fixture.store.commit(&fixture.scope, safe, 1).unwrap();
}

#[test]
fn old_checkpoint_dto_still_decodes_and_recovery_intent_cannot_store_authority() {
    let fixture = Fixture::new();
    let request = office_checkpoint(
        &fixture,
        &fixture.office_request("workbook", "pending", None),
        2,
    );
    let mut legacy = serde_json::to_value(&request).unwrap();
    legacy.as_object_mut().unwrap().remove("recovery_intent");
    assert!(
        serde_json::from_value::<NotebookCheckpointPutRequest>(legacy)
            .unwrap()
            .recovery_intent
            .is_none()
    );
    let mut unknown_version = request.clone();
    unknown_version.recovery_intent.as_mut().unwrap().version = 2;
    assert_eq!(
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, unknown_version, || Ok(()))
            .unwrap_err()
            .code,
        "notebook.recovery_version_unsupported"
    );
    let mut forbidden = serde_json::to_value(request.recovery_intent.unwrap()).unwrap();
    forbidden["scope_token"] = serde_json::to_value(&fixture.token).unwrap();
    assert!(serde_json::from_value::<NotebookRecoveryIntent>(forbidden).is_err());
}

#[test]
fn office_recovery_business_identity_survives_reauthorization_without_stored_tokens() {
    for already_committed in [false, true] {
        let fixture = Fixture::new();
        let mut request = fixture.office_request("workbook", "recover-after-reauthorization", None);
        request.draft_id = Some("office-draft".into());
        request.draft_generation = Some(2);
        let checkpoint = office_checkpoint(&fixture, &request, 2);
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
            .unwrap();
        if already_committed {
            fixture
                .store
                .commit(&fixture.scope, request.clone(), 1)
                .unwrap();
            fixture
                .store
                .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
                .unwrap();
        }
        let serialized = serde_json::to_string(
            &fixture
                .store
                .checkpoints(&fixture.scope, "office-instance")
                .unwrap()[0]
                .recovery_intent,
        )
        .unwrap();
        assert!(!serialized.contains("epoch-a") && !serialized.contains("scope_token"));
        let mut authorized = request.clone();
        authorized.scope_token.auth_epoch = "epoch-b".into();
        assert_eq!(
            commit_fingerprint(&request).unwrap(),
            commit_fingerprint(&authorized).unwrap()
        );
        let clear = NotebookCheckpointClearRequest {
            scope_token: authorized.scope_token.clone(),
            operation_id: authorized.operation_id.clone(),
            instance_id: "office-instance".into(),
            draft_id: "office-draft".into(),
            document_id: authorized.document_id.clone(),
            expected_checkpoint_revision: 1,
            through_generation: 2,
        };
        if already_committed {
            assert!(
                fixture
                    .store
                    .operation(&fixture.scope, &authorized.operation_id)
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                fixture
                    .store
                    .commit(&fixture.scope, authorized.clone(), 2)
                    .unwrap()
                    .receipt
                    .revision,
                1
            );
        } else {
            assert_eq!(
                fixture
                    .store
                    .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Ok(()))
                    .unwrap_err()
                    .code,
                "notebook.operation_unconfirmed"
            );
            assert_eq!(
                fixture
                    .store
                    .checkpoints(&fixture.scope, "office-instance")
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                fixture
                    .store
                    .commit_guarded(&fixture.scope, authorized.clone(), 2, || Err::<(), _>(
                        NotebookError::new("identity.changed")
                    ))
                    .unwrap_err()
                    .code,
                "identity.changed"
            );
            assert!(
                fixture
                    .store
                    .operation(&fixture.scope, &authorized.operation_id)
                    .unwrap()
                    .is_none()
            );
            fixture
                .store
                .commit(&fixture.scope, authorized.clone(), 3)
                .unwrap();
            let mut late = checkpoint;
            late.scope_token = authorized.scope_token.clone();
            fixture
                .store
                .checkpoint_guarded(&fixture.scope, late, || Ok(()))
                .unwrap();
        }
        assert!(
            fixture
                .store
                .checkpoint_clear_guarded(&fixture.scope, clear, || Ok(()))
                .unwrap()
                .cleared
        );
        let mut changed = authorized.clone();
        changed.document["title"] = json!("Not the original operation");
        changed.document["nativeDocument"]["title"] = json!("Not the original operation");
        assert_eq!(
            fixture
                .store
                .commit(&fixture.scope, changed, 4)
                .unwrap_err()
                .code,
            "notebook.operation_mismatch"
        );
        let another_owner = NotebookScope::new("c".repeat(64), "b".repeat(32)).unwrap();
        assert_eq!(
            fixture
                .store
                .commit(&another_owner, authorized, 4)
                .unwrap_err()
                .code,
            "notebook.scope_mismatch"
        );
        let legacy = fixture.request("legacy-epoch", None);
        assert_eq!(
            commit_fingerprint(&legacy).unwrap(),
            fingerprint(&legacy).unwrap()
        );
        let mut legacy_after_auth = legacy.clone();
        legacy_after_auth.scope_token.auth_epoch = "epoch-b".into();
        assert_ne!(
            commit_fingerprint(&legacy).unwrap(),
            commit_fingerprint(&legacy_after_auth).unwrap()
        );
    }
}

#[test]
fn replay_rejects_future_receipt_body_and_inconsistent_receipt_identity() {
    for future_body in [false, true] {
        let fixture = Fixture::new();
        let request = fixture.office_request("workbook", "original-receipt", None);
        let saved = fixture
            .store
            .commit(&fixture.scope, request.clone(), 1)
            .unwrap();
        let mut corrupted = serde_json::to_value(saved.clone()).unwrap();
        if future_body {
            corrupted["document"]["nativeDocument"]["formatVersion"] = json!(99);
        } else {
            corrupted["receipt"]["operation_id"] = json!("another-operation");
        }
        let bytes = serde_json::to_string(&corrupted).unwrap();
        let connection = Connection::open(fixture.database_path()).unwrap();
        connection
            .execute("UPDATE operations_v3 SET result=?1", [&bytes])
            .unwrap();
        drop(connection);
        let expected = if future_body {
            "notebook.office_version_unsupported"
        } else {
            "notebook.store_corrupt"
        };
        assert_eq!(
            fixture
                .store
                .operation(&fixture.scope, &request.operation_id)
                .unwrap_err()
                .code,
            expected
        );
        assert_eq!(
            fixture
                .store
                .commit(&fixture.scope, request.clone(), 2)
                .unwrap_err()
                .code,
            expected
        );
        assert_eq!(
            fixture
                .store
                .get(&fixture.scope, &request.document_id)
                .unwrap()
                .unwrap(),
            saved.document
        );
        let connection = Connection::open(fixture.database_path()).unwrap();
        assert_eq!(
            connection
                .query_row("SELECT result FROM operations_v3", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            bytes
        );
    }
}

#[test]
fn automatic_cleanup_requires_the_original_request_and_preserves_unknown_recovery() {
    let fixture = Fixture::new();
    let mut saved_request = fixture.office_request("workbook", "confirmed-original", None);
    saved_request.draft_id = Some("office-draft".into());
    saved_request.draft_generation = Some(2);
    fixture
        .store
        .commit(&fixture.scope, saved_request.clone(), 1)
        .unwrap();
    let mut different = saved_request.clone();
    different.document["title"] = json!("Different pending payload");
    different.document["nativeDocument"]["title"] = json!("Different pending payload");
    let pending = office_checkpoint(&fixture, &different, 2);
    fixture
        .store
        .checkpoint_guarded(&fixture.scope, pending.clone(), || Ok(()))
        .unwrap();
    let clear = NotebookCheckpointClearRequest {
        scope_token: fixture.token.clone(),
        operation_id: saved_request.operation_id.clone(),
        instance_id: "office-instance".into(),
        draft_id: "office-draft".into(),
        document_id: saved_request.document_id.clone(),
        expected_checkpoint_revision: 1,
        through_generation: 2,
    };
    assert_eq!(
        fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear.clone(), || Ok(()))
            .unwrap_err()
            .code,
        "notebook.operation_mismatch"
    );
    assert_eq!(
        fixture
            .store
            .checkpoints(&fixture.scope, "office-instance")
            .unwrap()
            .len(),
        1
    );
    let mut future_intent = serde_json::to_value(pending.recovery_intent.unwrap()).unwrap();
    future_intent["version"] = json!(99);
    let bytes = serde_json::to_string(&future_intent).unwrap();
    let connection = Connection::open(fixture.database_path()).unwrap();
    connection
        .execute("UPDATE checkpoints_v3 SET recovery_intent=?1", [&bytes])
        .unwrap();
    drop(connection);
    assert_eq!(
        fixture
            .store
            .checkpoint_clear_guarded(&fixture.scope, clear, || Ok(()))
            .unwrap_err()
            .code,
        "notebook.recovery_version_unsupported"
    );
    let mut next = fixture.office_request("workbook", "do-not-mutate-future-checkpoint", Some(1));
    next.draft_id = Some("office-draft".into());
    next.draft_generation = Some(3);
    assert_eq!(
        fixture
            .store
            .commit(&fixture.scope, next.clone(), 2)
            .unwrap_err()
            .code,
        "notebook.recovery_version_unsupported"
    );
    let mut replacement = office_checkpoint(&fixture, &next, 3);
    replacement.expected_checkpoint_revision = Some(1);
    assert_eq!(
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, replacement, || Ok(()))
            .unwrap_err()
            .code,
        "notebook.recovery_version_unsupported"
    );
    let connection = Connection::open(fixture.database_path()).unwrap();
    assert_eq!(
        connection
            .query_row("SELECT recovery_intent FROM checkpoints_v3", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        bytes
    );
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM operations_v3", [], |row| row
                .get::<_, u32>(0))
            .unwrap(),
        1
    );
}
