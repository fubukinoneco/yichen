//! Carry the installed parser's mixed-PDF handoff through the desktop's native
//! publication path. Only the material directory key changes with its new owner.
use super::{
    CatalogAuthorityRefreshInput, DesktopResourceManagerState, read_cold_catalog_resource,
};
use crate::resource_index_sources::ResourceIndexSources;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use yichen_contracts::{
    ResourceManagerResourceInfo, ResourceManagerScanScope, ResourceManagerSourceIssue,
};
use yichen_files::ControlledFileRegistry;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceManagerCredentialAcquirer, Stage1StructureCommitRequest,
    claim_manager_credential_template, commit_stage1_structure_selection,
    read_manager_resource_at_credential_path, resource_migration_set,
};
use yichen_runtime::StopReason;

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn evidence_input() -> (PathBuf, Value) {
    let id = std::env::var("YICHEN_TEST_RESOURCE_DB_RUN").unwrap();
    assert!(lower_hex(&id, 32));
    let out = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").unwrap());
    let runs = out.parent().unwrap().parent().unwrap();
    assert!(runs.ends_with(".tmp/managed-runs"));
    let input = runs.join(id);
    assert_ne!(out.parent().unwrap(), input);
    let receipt: Value =
        serde_json::from_slice(&fs::read(input.join("evidence/installed-db.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["phase"], "passed");
    assert_eq!(receipt["coverage"], json!({"delivered":3,"required":3}));
    assert_eq!(receipt["source_unchanged"], true);
    (input.join("scratch"), receipt)
}

fn database_resource(book: &Path, input: &Path, number: u64) -> ResourceManagerResourceInfo {
    let templates = tempfile::tempdir().unwrap();
    let template = ResourceManagerCredentialAcquirer::new()
        .acquire_managed(templates.path())
        .unwrap();
    let blank = book.join(&template);
    fs::copy(templates.path().join(template), &blank).unwrap();
    fs::copy(input.join("mixed.pdf"), book.join("mixed.pdf")).unwrap();
    let source = read_manager_resource_at_credential_path(&blank, 1).unwrap();
    let claimed = claim_manager_credential_template(&source, number, 2).unwrap();
    commit_stage1_structure_selection(Stage1StructureCommitRequest {
        credential_path: Path::new(&claimed.credential_absolute_path),
        source_resource: &claimed,
        selected_paths: &["mixed.pdf".into()],
        icon_source_paths_by_relative_path: &BTreeMap::new(),
        now_unix_ms: 3,
    })
    .unwrap()
    .resource
}

#[test]
#[ignore = "requires installed mixed-PDF handoff and an isolated PostgreSQL runtime"]
fn mixed_pdf_survives_publication_and_cold_reopen() {
    let (input, receipt) = evidence_input();
    let db = input.join("owner/db");
    let mut files = fs::read_dir(db.join("handoff")).unwrap();
    let file = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    let ingest = file.file_stem().unwrap().to_str().unwrap();
    assert!(lower_hex(
        ingest.strip_prefix("database_slice_").unwrap(),
        32
    ));
    let mut payload: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let hash = format!(
        "{:x}",
        Sha256::digest(fs::read(input.join("mixed.pdf")).unwrap())
    );
    assert_eq!(receipt["source"], hash);
    let old = payload["material_ref"].as_str().unwrap();
    let prefix = format!("work/{hash}/pdf/");
    let key = old
        .strip_prefix(&prefix)
        .unwrap()
        .strip_suffix("/material")
        .unwrap();
    assert!(lower_hex(key, 64));
    let material = db.join(old);
    let entries = payload["entries"].clone();
    assert_eq!(entries.as_array().unwrap().len(), 3);
    assert_eq!(
        entries[0]["attributes"]["yichen_database_slice"]["ingest_id"],
        ingest
    );

    let home = tempfile::tempdir().unwrap();
    let book = home.path().join("book");
    fs::create_dir(&book).unwrap();
    let cluster = home.path().join("pg");
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").unwrap());
    let secret = BootstrapCredential::generate().unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&secret)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, secret).unwrap();
    manager.start().unwrap();
    let key = WorkspaceDatabaseKey::new("b".repeat(32)).unwrap();
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    catalog
        .apply_migrations(&target, &resource_migration_set().unwrap())
        .unwrap();
    let store = PostgresResourceIdentityStore::new(catalog.connect(&target).unwrap());
    let claim = store.reserve(1000).unwrap();
    store
        .activate(claim.resource_id, claim.revision, 1001)
        .unwrap();
    let row = database_resource(&book, &input, claim.resource_id);
    let scope = ResourceManagerScanScope {
        scan_scope_id: "resource-catalog".into(),
        root_display_name: "Resources".into(),
        activated_at_unix_ms: 1002,
        generation: 1,
    };
    store
        .save_catalog("owner", 0, &scope, std::slice::from_ref(&row), 1003)
        .unwrap();
    let item = &row.items[0].item_id;
    let id = json!({"entry_id":row.entry_id,"resource_id":row.resource_id,"item_id":item});
    let mut source = id.clone();
    source["relative_ref"] = json!("mixed.pdf");
    source["credential_revision"] = json!(row.credential_revision);
    let staging = tempfile::tempdir().unwrap();
    let host = ResourceIndexSources::default();
    let inspect = host
        .dispatch(
            &store,
            "owner",
            staging.path(),
            "inspect_source",
            source.clone(),
            &|| Ok(()),
        )
        .unwrap();
    let new_key = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(&row.entry_id, row.resource_id, item)).unwrap())
    );
    let new_ref = format!("{prefix}{new_key}/material");
    let copied = staging.path().join(&new_ref);
    fs::create_dir_all(copied.join("assets")).unwrap();
    fs::copy(material.join("material.md"), copied.join("material.md")).unwrap();
    let mut images = Vec::new();
    for entry in entries.as_array().unwrap() {
        for (i, image) in entry["attributes"]["yichen_database_slice"]["images"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            let digest = image["sha256"].as_str().unwrap();
            assert!(lower_hex(digest, 64));
            let path = format!("assets/{digest}.png");
            assert_eq!(image["path"], path);
            let bytes = fs::read(material.join(&path)).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), digest);
            assert_eq!(receipt["images"][images.len()], digest);
            fs::write(copied.join(&path), &bytes).unwrap();
            images.push((entry["node_key"].clone(), i, bytes));
        }
    }
    assert_eq!(images.len(), 3);
    payload["material_ref"] = json!(new_ref);
    let handoff = format!("handoff/{ingest}.json");
    fs::create_dir(staging.path().join("handoff")).unwrap();
    fs::write(
        staging.path().join(&handoff),
        serde_json::to_vec(&payload).unwrap(),
    )
    .unwrap();
    let args = source.as_object_mut().unwrap();
    args.insert("source_sha256".into(), json!(hash));
    args.insert("stamp".into(), inspect["stamp"].clone());
    args.insert(
        "item_projection_sha256".into(),
        inspect["item_projection_sha256"].clone(),
    );
    args.insert("method".into(), json!("general"));
    args.insert("payload_ref".into(), json!(handoff));
    args.insert("ingest_id".into(), json!(ingest));
    let published = host
        .dispatch_guarded(
            &store,
            "owner",
            staging.path(),
            "publish_index",
            source,
            &|| Ok(()),
            || Ok(()),
        )
        .unwrap();
    let section = &published["section"]["section_sha256"];
    assert!(lower_hex(section.as_str().unwrap(), 64));
    drop(host);
    staging.close().unwrap();
    drop(store);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    manager.start().unwrap();
    let store = Arc::new(PostgresResourceIdentityStore::new(
        manager
            .database_catalog()
            .unwrap()
            .connect(&target)
            .unwrap(),
    ));
    let initial = store.load_catalog("owner").unwrap().unwrap();
    assert!(initial.resources.is_empty());
    let locators = store.load_catalog_locators("owner").unwrap();
    let runtime = store.load_catalog_runtime("owner").unwrap();
    assert_eq!((locators.len(), runtime.len()), (1, 1));
    assert_eq!(locators[0].entry_id, row.entry_id);
    assert_eq!(
        locators[0].credential_absolute_path,
        row.credential_absolute_path
    );
    let path = Path::new(&row.credential_absolute_path);
    let fresh = read_manager_resource_at_credential_path(path, 2000).unwrap();
    assert_ne!(
        fresh.entry_id, row.entry_id,
        "test must exercise a renamed credential"
    );
    assert!(
        read_cold_catalog_resource(&locators[0], None, 2000)
            .unwrap()
            .is_none()
    );
    let mut wrong = runtime[0].clone();
    wrong.entry_id = fresh.entry_id;
    assert!(
        read_cold_catalog_resource(&locators[0], Some(&wrong), 2000)
            .unwrap()
            .is_none()
    );
    let projection = DesktopResourceManagerState::new(
        Arc::new(ControlledFileRegistry::default()),
        home.path().join("workspace"),
    );
    projection
        .bind_authenticated_resource_workspace("owner", "personal")
        .unwrap();
    let fence = projection.capture_epoch_fence("owner".to_owned()).unwrap();
    assert!(
        projection.run_catalog_authority_refresh(CatalogAuthorityRefreshInput {
            on_progress: &|| {},
            identities: Arc::clone(&store),
            owner_id: "owner",
            workspace_id: "personal",
            fence: &fence,
            catalog: initial,
            locators: locators.clone(),
            runtime: runtime.clone(),
        })
    );
    let viewer = ResourceIndexSources::default();
    let empty = tempfile::tempdir().unwrap();
    let read = |owner: &str, op: &str, args| {
        viewer.dispatch(&store, owner, empty.path(), op, args, &|| Ok(()))
    };
    let listing = read("owner", "catalog", json!({})).unwrap();
    assert_eq!(
        listing["resources"][0]["database_completed_item_ids"],
        json!([item])
    );
    let document = read("owner", "read_publication", id.clone()).unwrap();
    assert_eq!(&document["section"]["section_sha256"], section);
    assert_eq!(document["document"]["entries"], entries);
    for (slice, i, bytes) in images {
        let mut args = id.clone();
        args["publication_ref"] = section.clone();
        args["slice_id"] = slice;
        args["image_index"] = json!(i);
        let image = read("owner", "read_publication_image", args.clone()).unwrap();
        assert!(image["next_offset"].is_null());
        assert_eq!(
            STANDARD
                .decode(image["data_base64"].as_str().unwrap())
                .unwrap(),
            bytes
        );
        assert_eq!(
            read("other", "read_publication_image", args.clone()).unwrap_err(),
            "resource_manager.database_source_unavailable"
        );
        args["publication_ref"] = json!("0".repeat(64));
        assert_eq!(
            read("owner", "read_publication_image", args).unwrap()["status"],
            "publication_changed"
        );
    }
    // Use a different valid package at the exact same test path, including
    // the case where its path-derived ID happens to match the locator.
    let other = home.path().join("other");
    fs::create_dir(&other).unwrap();
    let replacement = database_resource(&other, &input, row.resource_id + 1);
    assert_eq!(path.parent(), Some(book.as_path()));
    fs::copy(replacement.credential_absolute_path, path).unwrap();
    assert_eq!(
        read("owner", "read_publication", id).unwrap_err(),
        "resource_manager.database_source_changed"
    );
    let mut exact = locators[0].clone();
    let mut state = runtime[0].clone();
    exact.entry_id = wrong.entry_id;
    state.entry_id.clone_from(&exact.entry_id);
    assert_eq!(
        read_cold_catalog_resource(&exact, Some(&state), 3000).unwrap_err(),
        ResourceManagerSourceIssue::CredentialContentInvalid
    );
    eprintln!(
        "cold_pg_credential section={section} source={hash} rebound=1 entries=3 png=3 stale_denied=3 foreign_denied=3 replacement_denied=1"
    );
    drop(store);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
}
