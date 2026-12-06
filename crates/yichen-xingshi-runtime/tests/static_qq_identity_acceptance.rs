use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use yichen_jobs::job_migration_set;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    PostgresRuntimeErrorKind, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BusinessMutationRequest, PostgresXingshiFormalStore, RuntimeIdentityLookup,
    RuntimeIdentityResolveRequest, XingshiFormalErrorKind, beichen_governance_migration_set,
    runtime_identity_account_key, xingshi_formal_migration_set,
};

const WORKSPACE_BYTES: [u8; 32] = [b'8'; 32];
const WORKSPACE: &str = match std::str::from_utf8(&WORKSPACE_BYTES) {
    Ok(workspace) => workspace,
    Err(_) => panic!("fixture workspace bytes must be ASCII hex"),
};

fn fixture_workspace_key() -> WorkspaceDatabaseKey {
    assert_eq!(WORKSPACE.len(), 32, "fixture workspace UTF-8 byte length");
    assert!(
        WORKSPACE.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "fixture workspace must contain only lowercase ASCII hex",
    );
    let key = WorkspaceDatabaseKey::new(WORKSPACE)
        .expect("fixture workspace must be 32 lowercase hex characters before PostgreSQL starts");
    assert_eq!(key.as_str(), WORKSPACE);
    assert_eq!(
        DatabaseTarget::workspace(&key).database_name(),
        format!("yichen_ws_{WORKSPACE}"),
    );
    key
}

#[test]
fn static_qq_fixture_database_key_is_validated_without_postgres() {
    println!("fixture workspace UTF-8 bytes={}", WORKSPACE.len());
    let key = fixture_workspace_key();
    assert_eq!(key.as_str(), "8".repeat(32));
    let original_invalid_shape = format!("{}aa", key.as_str());
    assert_eq!(original_invalid_shape.len(), 34);
    assert_eq!(
        WorkspaceDatabaseKey::new(original_invalid_shape)
            .expect_err("the original 34-character fixture must fail without starting PostgreSQL")
            .kind(),
        PostgresRuntimeErrorKind::DatabaseNameInvalid,
    );
}

struct Cluster(PostgresProcessManager);
impl Drop for Cluster {
    fn drop(&mut self) {
        self.0
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated cluster");
    }
}

fn channel(endpoint: &str, account: &str) -> Value {
    json!({"action":"upsert", "ingress_domain":"external_channel", "stable_endpoint":endpoint,
        "channel_account_id":account, "nicknames":["Reference only"], "attributes":{"card":["Custom reference"]}})
}

fn create(channels: Vec<Value>) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: "relationship_records".to_owned(),
        action: "create".to_owned(),
        record_id: None,
        person_id: None,
        expected_revision: None,
        expected_modified_at_unix_ms: None,
        payload: Some(
            json!({"objective_identity_attributes":{"custom_alias":"Source-backed alias"},
            "channel_identities":channels, "objective_relationships":[], "subjective_relationships":[],
            "subjective_affinity":0, "knowledge_and_experiences":[],
            "long_term_summary":"Source-backed synthetic identity.", "occurred_week":"2026-W40"}),
        ),
        reason: "Isolated identity contract fixture".to_owned(),
        source_refs: vec!["synthetic:static-qq-identity".to_owned()],
    }
}

fn update(person: &str, modified_at: u64, patches: Vec<Value>) -> BusinessMutationRequest {
    let mut request = create(Vec::new());
    request.action = "update".to_owned();
    request.person_id = Some(person.to_owned());
    request.expected_modified_at_unix_ms = Some(modified_at);
    request.payload = Some(json!({"channel_identities":patches}));
    request
}

fn resolve(endpoint: &str, account: &str) -> RuntimeIdentityResolveRequest {
    RuntimeIdentityResolveRequest {
        workspace_id: WORKSPACE.to_owned(),
        ingress_domain: "external_channel".to_owned(),
        stable_endpoint: endpoint.to_owned(),
        channel_account_id: account.to_owned(),
    }
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates only an isolated PostgreSQL cluster"]
fn static_qq_write_resolve_replace_and_conflict_keep_custom_and_live_scopes_intact() {
    let workspace_key = fixture_workspace_key();
    let target = DatabaseTarget::workspace(&workspace_key);
    let migrations = [
        job_migration_set().expect("fixture job migrations"),
        xingshi_formal_migration_set().expect("fixture current formal migrations"),
        beichen_governance_migration_set().expect("fixture governance migrations"),
    ];
    let static_key = runtime_identity_account_key("external_channel", "qq", "20002")
        .expect("fixture static QQ key");
    let exact_key = runtime_identity_account_key("external_channel", "qq:30003", "20002")
        .expect("fixture exact QQ key");
    let credential = BootstrapCredential::from_secret("9".repeat(64))
        .expect("fixture bootstrap credential");
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let temporary_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    fs::create_dir_all(&temporary_root).unwrap();
    let temporary_root = temporary_root.canonicalize().unwrap();
    let root = temporary_root.join(format!("static-qq-identity-{}-{now}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut cluster =
        Cluster(PostgresProcessManager::new(&runtime, root.join("cluster"), credential).unwrap());
    cluster.0.start().unwrap();
    let catalog = cluster.0.database_catalog().unwrap();
    catalog.ensure_workspace_database(&workspace_key).unwrap();
    for migration in &migrations {
        catalog.apply_migrations(&target, migration).unwrap();
    }
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let mut inspect = catalog.connect(&target).unwrap();

    // No connector, bot configuration, online endpoint or application is started.
    let request = create(vec![channel("qq", " 00020002 "), channel("qq", "20002")]);
    let created = store
        .mutate_business(WORKSPACE, "static-qq-create", &request)
        .unwrap();
    let person = created.person_id.as_deref().unwrap();
    assert_eq!(
        store
            .mutate_business(WORKSPACE, "static-qq-create", &request)
            .unwrap(),
        created
    );
    let profile = store
        .get_relationship_by_person_id(WORKSPACE, person)
        .unwrap()
        .unwrap();
    assert_eq!(profile.channel_identity_index[&static_key], "20002");
    assert_eq!(profile.channel_identities["qq"].account_ids.len(), 1);
    assert_eq!(profile.channel_identities["qq"].nicknames.len(), 1);
    inspect
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
        channel_identities_json=(channel_identities_json - 'qq')
          || jsonb_build_object('external_channel:qq',channel_identities_json -> 'qq')
        WHERE workspace_id=$1 AND person_id=$2",
            &[&WORKSPACE, &person],
        )
        .unwrap();
    for endpoint in ["qq:30003", "qq:40004", "onebot:30003", "qq"] {
        let hit = store
            .resolve_runtime_identity(&resolve(endpoint, "20002"))
            .unwrap()
            .unwrap();
        assert_eq!(hit.person_id, person);
        assert_eq!(hit.account_key, static_key);
        assert_eq!(
            hit.person_profile.unwrap().objective_identity_attributes["custom_alias"],
            "Source-backed alias"
        );
    }
    assert_eq!(
        store
            .try_resolve_runtime_identity(&resolve("qq:30003", "20002"))
            .unwrap()
            .unwrap()
            .person_id,
        person
    );
    for endpoint in ["matrix:30003", "yichen_framework:30003"] {
        assert!(
            store
                .resolve_runtime_identity(&resolve(endpoint, "20002"))
                .unwrap()
                .is_none()
        );
    }
    let mut native = resolve("beichen-global", "20002");
    native.ingress_domain = "yichen_native".to_owned();
    assert!(store.resolve_runtime_identity(&native).unwrap().is_none());
    assert_eq!(
        store
            .mutate_business(
                WORKSPACE,
                "static-qq-invalid",
                &create(vec![channel("qq", "nickname")])
            )
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );

    let custom = store
        .mutate_business(
            WORKSPACE,
            "custom-channel-create",
            &create(vec![channel("matrix:homeserver", "20002")]),
        )
        .unwrap();
    let custom_person = custom.person_id.as_deref().unwrap();
    let custom_before = store
        .get_relationship_by_person_id(WORKSPACE, custom_person)
        .unwrap()
        .unwrap();
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve("matrix:homeserver", "20002"))
            .unwrap()
            .unwrap()
            .person_id,
        custom_person
    );
    assert!(
        store
            .resolve_runtime_identity(&resolve("matrix:other", "20002"))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .resolve_runtime_identity(&resolve("matrix:homeserver", "Reference only"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .mutate_business(
                WORKSPACE,
                "static-qq-cross-person",
                &update(
                    custom_person,
                    custom.revision.unwrap(),
                    vec![channel("qq:30003", "20002")]
                )
            )
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert_eq!(
        store
            .get_relationship_by_person_id(WORKSPACE, custom_person)
            .unwrap()
            .unwrap(),
        custom_before
    );
    assert_eq!(
        store
            .mutate_business(
                WORKSPACE,
                "static-qq-duplicate-person",
                &create(vec![channel("qq", "20002")])
            )
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );

    let live = store
        .mutate_business(
            WORKSPACE,
            "live-qq-create",
            &create(vec![channel("qq:30003", "40004")]),
        )
        .unwrap();
    let live_person = live.person_id.as_deref().unwrap();
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve("qq:30003", "40004"))
            .unwrap()
            .unwrap()
            .person_id,
        live_person
    );
    assert!(
        store
            .resolve_runtime_identity(&resolve("qq:other", "40004"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .mutate_business(
                WORKSPACE,
                "static-qq-claim-live",
                &create(vec![channel("qq", "40004")])
            )
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    let live_alias = store
        .mutate_business(
            WORKSPACE,
            "static-qq-same-person",
            &update(
                live_person,
                live.revision.unwrap(),
                vec![channel("qq", "40004")],
            ),
        )
        .unwrap();
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve("qq:30003", "40004"))
            .unwrap()
            .unwrap()
            .person_id,
        live_person
    );
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve("qq:other", "40004"))
            .unwrap()
            .unwrap()
            .person_id,
        live_person
    );
    assert!(live_alias.revision.unwrap() > live.revision.unwrap());

    let mut remove = channel("qq", " 00020002 ");
    remove["action"] = json!("remove");
    let removed = store
        .mutate_business(
            WORKSPACE,
            "static-qq-remove",
            &update(person, created.revision.unwrap(), vec![remove]),
        )
        .unwrap();
    assert!(
        store
            .resolve_runtime_identity(&resolve("qq:30003", "20002"))
            .unwrap()
            .is_none()
    );
    store
        .mutate_business(
            WORKSPACE,
            "static-qq-replace",
            &update(
                person,
                removed.revision.unwrap(),
                vec![channel("qq", "20002")],
            ),
        )
        .unwrap();
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve("qq:30003", "20002"))
            .unwrap()
            .unwrap()
            .person_id,
        person
    );

    // Simulate contradictory legacy state; current business writes above reject it.
    let details = json!({"account_ids":[{"account_id":"20002", "account_key":exact_key,
        "ingress_domain":"external_channel", "stable_endpoint":"qq:30003"}], "nicknames":[], "attributes":{}});
    inspect
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
        channel_identity_index_json=channel_identity_index_json || $3::jsonb,
        channel_identities_json=channel_identities_json || $4::jsonb
        WHERE workspace_id=$1 AND person_id=$2",
            &[
                &WORKSPACE,
                &custom_person,
                &json!({exact_key.clone():"20002"}),
                &json!({"qq":details}),
            ],
        )
        .unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_account_bindings
        (workspace_id,account_key,account_value,record_id,person_id,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,$2,'20002',$3,$3,1,1)", &[&WORKSPACE, &exact_key, &custom_person]).unwrap();
    let RuntimeIdentityLookup::Conflict {
        candidate_person_ids,
        revision,
    } = store
        .lookup_runtime_identity(&resolve("qq:30003", "20002"))
        .unwrap()
    else {
        panic!("contradictory identity must not select a person");
    };
    let mut expected = vec![person.to_owned(), custom_person.to_owned()];
    expected.sort();
    assert_eq!(candidate_person_ids, expected);
    assert!(revision >= 1);
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve("qq:30003", "20002"))
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert_eq!(
        store
            .try_resolve_runtime_identity(&resolve("qq:30003", "20002"))
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    let rejected_receipts: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.business_mutation_receipts
        WHERE workspace_id=$1 AND mutation_id = ANY($2)",
            &[
                &WORKSPACE,
                &vec![
                    "static-qq-cross-person",
                    "static-qq-duplicate-person",
                    "static-qq-claim-live",
                ],
            ],
        )
        .unwrap()
        .get(0);
    assert_eq!(rejected_receipts, 0);

    drop(inspect);
    drop(store);
    drop(catalog);
    drop(cluster);
    assert_eq!(root.parent(), Some(temporary_root.as_path()));
    fs::remove_dir_all(root).expect("remove only the newly created isolated cluster");
}
