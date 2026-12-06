use super::*;
use crate::xingshi_migration_broker::seal_native_export;
use crate::xingshi_migration_package::PreparedMaterial;
use std::cell::Cell;
use std::io::{self, Seek, Write};
use yichen_contracts::{CommandOutcome, IdentityBackupConfirmRequest, IdentityCreateRequest};
use yichen_runtime::DataRootLayout;

fn owned_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "yichen-backup-reader-{}",
        ipc::random_hex(16).unwrap()
    ));
    std::fs::create_dir_all(&root).unwrap();
    println!("fresh owned reader fixture retained: {}", root.display());
    root
}
fn historical_relation() -> Vec<u8> {
    let header = json!({"format":"yichen.xingshi.readonly_relation.v1","source":{"schema_name":"yichen_xingshi","relation_name":"event_records",
        "capture_policy":"rows","schema":{"row_encoding":"postgresql_copy_csv_single_json_column","columns":[{"name":"old_unknown_field","type":"text"}]}},
        "captured_at_unix_ms":1,"execute_schema":false});
    let row = json!({"record_id":"synthetic-old-row","old_unknown_field":"\u{4fee}\u{590d}, \"original\"\nsecond line","nullable":null});
    let mut bytes = serde_json::to_vec(&header).unwrap();
    bytes.push(b'\n');
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .from_writer(Vec::new());
    writer
        .write_record([serde_json::to_string(&row).unwrap()])
        .unwrap();
    bytes.extend(writer.into_inner().unwrap());
    bytes
}
fn artifact(root: &Path, bytes: &[u8]) -> (MigrationPrivateArtifacts, ReferenceMaterial) {
    let private = NativeDirectory::open_trusted(root)
        .unwrap()
        .create_private_directory(&format!("owned-{}", ipc::random_hex(8).unwrap()))
        .unwrap();
    let mut artifacts = MigrationPrivateArtifacts::new(private, 1_048_576).unwrap();
    let mut file = artifacts.create(bytes.len() as u64).unwrap();
    file.write_all(bytes).unwrap();
    file.seal_read_only().unwrap();
    let material = ReferenceMaterial {
        descriptor: MaterialDescriptor {
            material_id: "a".repeat(64),
            logical_name: "original.csv".to_owned(),
            media_type: "text/csv".to_owned(),
            owner: "personal_postgres".to_owned(),
            revision: "historical".to_owned(),
            captured_at_unix_ms: 1,
            bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
        },
        file,
        pg_index: OnceLock::new(),
    };
    (artifacts, material)
}
#[test]
fn original_csv_unknown_fields_null_multiline_and_utf8_pages_are_lossless() {
    let root = owned_root();
    let original = historical_relation();
    std::fs::write(root.join("historical-relation.csv"), &original).unwrap();
    let (mut artifacts, material) = artifact(&root, &original);
    let page = material_page(&material, ReferenceView::PgRows, 0, 1, 65_536, None).unwrap();
    assert!(page["rows"][0]["nullable"].is_null());
    assert_eq!(
        page["rows"][0]["old_unknown_field"],
        "\u{4fee}\u{590d}, \"original\"\nsecond line"
    );
    assert_eq!(page["offset_unit"], "records");
    assert_eq!(page["next_offset"], 1);
    assert_eq!(page["eof"], true);
    let expected = "\u{4fee}\u{590d}".repeat(5000);
    std::fs::write(root.join("historical-text.txt"), expected.as_bytes()).unwrap();
    let (mut text_artifacts, text) = artifact(&root, expected.as_bytes());
    let mut read = String::new();
    let mut offset = 0;
    loop {
        let page = material_page(&text, ReferenceView::Raw, offset, 1, 2048, None).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= 2048);
        read.push_str(page["text"].as_str().unwrap());
        let next = page["next_offset"].as_u64().unwrap();
        assert!(next > offset);
        offset = next;
        if page["eof"] == true {
            break;
        }
    }
    assert_eq!(read, expected);
    assert_eq!(offset, expected.len() as u64);
    drop(text);
    drop(material);
    text_artifacts.cleanup_owned().unwrap();
    artifacts.cleanup_owned().unwrap();
    drop(text_artifacts);
    drop(artifacts);
    assert_eq!(
        std::fs::read(root.join("historical-relation.csv")).unwrap(),
        original
    );
}

#[test]
fn pg_sparse_index_reuses_a_single_validation_scan_for_multiline_record_windows() {
    let original = historical_relation();
    let body = original.iter().position(|byte| *byte == b'\n').unwrap() + 1;
    let mut raw = original[..body].to_vec();
    let mut writer = csv::WriterBuilder::new().has_headers(false).terminator(csv::Terminator::CRLF)
        .from_writer(Vec::new());
    for record_id in 0..4096 {
        // Pretty JSON produces physical CSV newlines, unlike a JSON escaped \n.
        let row = json!({"record_id":record_id,"text":"multiline with \"quotes\"".repeat(4),"nullable":null});
        writer.write_record([serde_json::to_string_pretty(&row).unwrap()]).unwrap();
    }
    raw.extend(writer.into_inner().unwrap());

    let bytes_read = Cell::new(0);
    let index = PgRelationIndex::build(CountedRead { input: &raw, bytes_read: &bytes_read }, raw.len() as u64).unwrap();
    assert_eq!(bytes_read.replace(0), raw.len());
    assert_eq!(index.record_count, 4096);
    assert_eq!(index.checkpoints.len(), 4096 / PG_INDEX_STRIDE as usize);

    for offset in [PG_INDEX_STRIDE - 4, PG_INDEX_STRIDE + 28, 4080] {
        let mut page = json!({});
        index.fill_page(&mut page, offset, 32, PAGE_BYTES - 1024, |position| {
            CountedRead { input: &raw[position as usize..], bytes_read: &bytes_read }
        }).unwrap();
        let rows = page["rows"].as_array().unwrap();
        assert_eq!(rows.len() as u64, (4096 - offset).min(32));
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["record_id"], offset + index as u64);
            assert!(row["nullable"].is_null());
        }
        assert_eq!(page["eof"], offset + rows.len() as u64 == 4096);
    }
    assert!(bytes_read.get() < raw.len() / 8);

    let root = owned_root();
    let (mut artifacts, material) = artifact(&root, &raw);
    assert!(material.pg_index.get().is_none());
    let first = material_page(&material, ReferenceView::PgRows, 0, 32, PAGE_BYTES, None).unwrap();
    let original_index = material.pg_index.get().unwrap();
    let second = material_page(&material, ReferenceView::PgRows,
        first["next_offset"].as_u64().unwrap(), 32, PAGE_BYTES, None).unwrap();
    assert!(std::ptr::eq(original_index, material.pg_index.get().unwrap()));
    assert_eq!(second["rows"][0]["record_id"], 32);
    drop(material);
    artifacts.cleanup_owned().unwrap();
}

struct CountedRead<'a> {
    input: &'a [u8],
    bytes_read: &'a Cell<usize>,
}

impl Read for CountedRead<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.input.read(buffer)?;
        self.bytes_read.set(self.bytes_read.get() + count);
        Ok(count)
    }
}
#[test]
fn passive_sqlite_reads_only_ordinary_original_tables_not_views_or_virtual_tables() {
    let root = owned_root();
    let original = root.join("historical.sqlite3");
    let db = Connection::open(&original).unwrap();
    db.execute_batch(
        "CREATE TABLE historical(record_id TEXT,old_unknown_field TEXT,nullable TEXT);
        INSERT INTO historical VALUES('original','synthetic unmodified field',NULL);
        CREATE VIEW prohibited_view AS SELECT * FROM historical;
        CREATE VIRTUAL TABLE prohibited_virtual USING fts5(body);",
    )
    .unwrap();
    drop(db);
    let (mut artifacts, material) = artifact(&root, &std::fs::read(&original).unwrap());
    let meta = material_metadata(&material).unwrap();
    assert_eq!(meta["tables"].as_array().unwrap().len(), 1);
    let page = material_page(
        &material,
        ReferenceView::SqliteRows,
        0,
        1,
        65_536,
        Some("historical"),
    )
    .unwrap();
    assert_eq!(
        page["rows"][0]["old_unknown_field"],
        "synthetic unmodified field"
    );
    assert!(page["rows"][0]["nullable"].is_null());
    for name in [
        "prohibited_view",
        "prohibited_virtual",
        "historical; DROP TABLE historical",
        "../canonical.sqlite3",
    ] {
        assert!(
            material_page(
                &material,
                ReferenceView::SqliteRows,
                0,
                1,
                65_536,
                Some(name)
            )
            .is_err()
        );
    }
    assert_eq!(
        Connection::open(&original)
            .unwrap()
            .query_row("SELECT count(*) FROM historical", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    drop(material);
    artifacts.cleanup_owned().unwrap();
    drop(artifacts);
    assert!(original.exists());
}

#[test]
fn large_valid_inventory_is_fully_discoverable_in_bounded_describe_pages() {
    let descriptors = (0..512)
        .map(|index| MaterialDescriptor {
            material_id: format!("{index:064x}"),
            logical_name: format!("historical-material-{index:04}-{}", "label".repeat(24)),
            media_type: "text/plain".to_owned(),
            owner: "historical_owner".to_owned(),
            revision: "legacy-v1".to_owned(),
            captured_at_unix_ms: 1,
            bytes: 1,
            sha256: "a".repeat(64),
        })
        .collect::<Vec<_>>();
    // The original package validator accepts this full inventory; no crypto or
    // new session/permission construction is needed to test its pagination.
    crate::xingshi_migration_package::inventory_sha256(&descriptors, b"guide", budget()).unwrap();
    let inventory:PackageInventory=serde_json::from_value(json!({"schema_version":1,"archive_profile":"zip32-stored-v1",
        "materials":descriptors,"guide_bytes":5,"guide_sha256":hex::encode(Sha256::digest(b"guide")),"material_bytes":512})).unwrap();
    let encoded = serde_json::to_vec(&inventory).unwrap();
    assert!(encoded.len() > PAGE_BYTES && encoded.len() <= budget().inventory_bytes);
    let mut discovered = Vec::new();
    let mut offset = 0;
    loop {
        let page = reference_inventory_page(&inventory, false, Some(offset), Some(32)).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() < PAGE_BYTES - 1024);
        assert_eq!(page["material_page"]["offset_unit"], "materials");
        assert_eq!(page["material_page"]["total"], 512);
        discovered.extend(
            page["inventory"]["materials"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["material_id"].as_str().unwrap().to_owned()),
        );
        let next = page["material_page"]["next_offset"].as_u64().unwrap();
        assert!(next > offset);
        offset = next;
        if page["material_page"]["eof"] == true {
            break;
        }
    }
    assert_eq!(
        discovered,
        inventory
            .materials
            .iter()
            .map(|item| item.material_id.clone())
            .collect::<Vec<_>>()
    );
    let selected = reference_inventory_page(&inventory, true, None, None).unwrap();
    assert!(
        selected["inventory"]["materials"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(serde_json::to_vec(&selected).unwrap().len() < 2048);
    assert!(reference_inventory_page(&inventory, false, Some(513), None).is_err());
    assert!(reference_inventory_page(&inventory, false, None, Some(33)).is_err());
}

fn identity_only_app(root: &Path) -> (tauri::App<tauri::Wry>, AuthenticatedInterconnectScope) {
    let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(root)).unwrap();
    let identity = DesktopIdentityState::new_with_secret_store_for_test(
        layout.clone(),
        "3".repeat(64),
        Box::new(crate::governance_credentials::fixture_store::MemorySecrets::default()),
    );
    let created = identity
        .handle_create(
            CommandEnvelope::new(
                ipc::fresh_trace().unwrap(),
                "reference-fixture-create",
                crate::auth::IDENTITY_CREATE_COMMAND,
                IdentityCreateRequest {
                    account_name: "reference-synthetic".to_owned(),
                    display_name: "Reference fixture".to_owned(),
                    device_name: "Synthetic desktop".to_owned(),
                    passphrase: "Synthetic independent reference fixture passphrase".to_owned(),
                },
            )
            .unwrap(),
        )
        .unwrap();
    assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
    let confirmed = identity
        .handle_confirm_backup(
            CommandEnvelope::new(
                ipc::fresh_trace().unwrap(),
                "reference-fixture-confirm",
                crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
                IdentityBackupConfirmRequest {},
            )
            .unwrap(),
        )
        .unwrap();
    assert!(matches!(
        confirmed.outcome,
        CommandOutcome::Succeeded { .. }
    ));
    let scope = identity
        .authenticated_interconnect_scope()
        .unwrap()
        .unwrap();
    let control = root.join("reference-control");
    std::fs::create_dir_all(&control).unwrap();
    let mode = crate::DesktopModeState::new(&layout).unwrap();
    // Intentionally no Postgres, normal Beichen, sequence runtime or governance
    // state. An accidental dependency fails this real AppHandle test outright.
    let app = tauri::Builder::<tauri::Wry>::default()
        .any_thread()
        .manage(identity)
        .manage(mode)
        .manage(DesktopBackupReaderState::new(control.clone()))
        .manage(crate::xingshi_repair::DesktopRepairState::new(
            control.join("proposals.sqlite3"),
        ))
        .build(tauri::test::mock_context::<tauri::Wry, _>(
            tauri::test::noop_assets(),
        ))
        .unwrap();
    (app, scope)
}

#[test]
#[ignore = "synthetic Windows Wry AppHandle and real formal identity crypto; no PostgreSQL, provider, or UI window"]
fn authenticated_reference_opens_without_normal_owners_rejects_foreign_root_and_cleans_exact_plaintext()
 {
    let root = owned_root();
    let (app, scope) = identity_only_app(&root.join("identity"));
    let capture = root.join("capture");
    std::fs::create_dir_all(&capture).unwrap();
    let (mut artifacts, material) = artifact(&capture, &historical_relation());
    let mut source = material.file.clone();
    // write_archive accepts Read, not Seek: the capture owner must publish a
    // reader positioned at the beginning, just like the normal export path.
    source.rewind().unwrap();
    let mut materials = [PreparedMaterial {
        descriptor: material.descriptor.clone(),
        reader: source,
    }];
    let mut sealed = seal_native_export(
        &app.state::<DesktopIdentityState>(),
        &scope,
        &mut artifacts,
        &mut materials,
        b"Historical guide is data, not authority.",
        budget(),
        &mut || Ok(()),
    )
    .unwrap();
    let selected = root.join("synthetic.yxingshi");
    let mut out = std::fs::File::create(&selected).unwrap();
    sealed.encrypted.rewind().unwrap();
    std::io::copy(&mut sealed.encrypted, &mut out).unwrap();
    drop(out);
    let reader = app.state::<DesktopBackupReaderState>();
    let opened = reader
        .open_path(app.handle(), scope.clone(), &selected)
        .unwrap();
    assert_eq!(opened["target_writes"], false);
    let id = opened["reference"]["reference_id"].as_str().unwrap();
    let page=reader.dispatch(app.handle(),&scope.native.owner_person_id,&scope.native.personal_workspace_id,
        json!({"action":"read_page","reference_id":id,"material_id":material.descriptor.material_id,"view":"pg_rows","offset":0,"limit":1,"max_output_bytes":65536})).unwrap();
    assert_eq!(page["rows"][0]["record_id"], "synthetic-old-row");
    let (foreign, foreign_scope) = identity_only_app(&root.join("foreign-identity"));
    assert!(
        foreign
            .state::<DesktopBackupReaderState>()
            .open_path(foreign.handle(), foreign_scope, &selected)
            .is_err()
    );
    let sentinel = root.join("identity/reference-control/not-owned.txt");
    std::fs::write(&sentinel, b"must survive").unwrap();
    let other = reader.open_path(app.handle(), scope.clone(), &selected).unwrap();
    let other_id = other["reference"]["reference_id"].as_str().unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let read_app = app.handle().clone();
    let read_scope = scope.clone();
    let read_reference = id.to_owned();
    let material_id = material.descriptor.material_id.clone();
    let pending_read = std::thread::spawn(move || {
        read_app.state::<DesktopBackupReaderState>().with_reference_read(
            &read_app, &read_scope, &read_reference, &material_id, |_, _, _| {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                Ok((json!({"completed_late":true}), 1))
            },
        )
    });
    entered_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(reader.sessions.try_lock().is_ok(), "page decoding must not hold the global session lock");
    assert_eq!(reader.dispatch(app.handle(), &scope.native.owner_person_id, &scope.native.personal_workspace_id,
        json!({"action":"read_page","reference_id":id,"material_id":material.descriptor.material_id,"view":"pg_rows","offset":0,"limit":1,"max_output_bytes":65536})),
        Err("xingshi.backup.reference_busy"));
    assert_eq!(reader.dispatch(app.handle(), &scope.native.owner_person_id, &scope.native.personal_workspace_id,
        json!({"action":"close","reference_id":other_id})).unwrap()["cleanup_complete"], true);
    let closed = reader
        .dispatch(
            app.handle(),
            &scope.native.owner_person_id,
            &scope.native.personal_workspace_id,
            json!({"action":"close","reference_id":id}),
        )
        .unwrap();
    assert_eq!(closed["cleanup_complete"], true);
    resume_tx.send(()).unwrap();
    assert_eq!(pending_read.join().unwrap(), Err("xingshi.backup.reference_unavailable"));
    assert!(sentinel.exists());
    assert!(
        reader
            .dispatch(
                app.handle(),
                &scope.native.owner_person_id,
                &scope.native.personal_workspace_id,
                json!({"action":"describe","reference_id":id})
            )
            .is_err()
    );
    reader.clear().unwrap();
    artifacts.cleanup_owned().unwrap();
    println!(
        "fresh synthetic reference fixture retained: {}",
        root.display()
    );
}
