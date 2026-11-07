use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use postgres::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_jobs::job_migration_set;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresDatabaseCatalog, PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BackupRequest, BindNativePrincipalRequest, BindVerifiedChannelAccountRequest,
    BootstrapInstallationRootRequest, BootstrapObjectiveRepairDisposition, BusinessMutationRequest,
    CORE_ADMIN_GROUP_ID, CurrentInstallationPersonRead, PostgresGovernanceStore,
    PostgresXingshiFormalStore, ReadCurrentInstallationPersonRequest,
    RuntimeIdentityResolveRequest, XingshiFormalError, XingshiFormalErrorKind, XingshiJsonlBackupService,
    XingshiOfflineRestoreRequest, XingshiRestoreMode, beichen_governance_migration_set,
    runtime_identity_account_key, xingshi_formal_migration_set,
};

const WORKSPACE: &str = "cccccccccccccccccccccccccccccccc";
const ROOT_PERSON: &str = "PID_CHANNEL_ROOT";

struct Cluster(PostgresProcessManager);
impl Drop for Cluster {
    fn drop(&mut self) {
        self.0
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated test cluster");
    }
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates one isolated PostgreSQL cluster"]
fn verified_current_installation_person_read_is_readonly_and_fails_closed() {
    fn snapshot(client: &mut Client) -> BTreeMap<&'static str, Vec<Value>> {
        let mut transaction = client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .unwrap();
        let mut result = BTreeMap::new();
        for table in [
            "yichen_xingshi.relationship_records",
            "yichen_xingshi.relationship_account_bindings",
            "yichen_xingshi.relationship_person_identity_registry",
            "yichen_xingshi.backup_change_ledger",
            "yichen_xingshi.incremental_backup_cursors",
            "yichen_xingshi.business_mutation_receipts",
            "beichen_governance.installation_root_binding",
            "beichen_governance.permission_groups",
            "beichen_governance.governance_state",
            "beichen_governance.external_core_admins",
            "beichen_governance.governance_proposals",
            "beichen_governance.governance_proposal_voters",
            "beichen_governance.governance_votes",
            "beichen_governance.consumed_reauth_receipts",
            "beichen_governance.governance_apply_receipts",
            "beichen_governance.governance_override_events",
        ] {
            let rows = transaction
                .query(
                    &format!(
                        "SELECT to_jsonb(record) AS payload FROM {table} AS record
                         ORDER BY to_jsonb(record)::text LIMIT 257"
                    ),
                    &[],
                )
                .unwrap();
            assert!(rows.len() <= 256, "isolated fixture snapshot bound: {table}");
            result.insert(table, rows.into_iter().map(|row| row.get("payload")).collect());
        }
        transaction.commit().unwrap();
        result
    }

    fn read_unchanged(
        governance: &PostgresGovernanceStore,
        inspect: &mut Client,
        request: &ReadCurrentInstallationPersonRequest,
        case: &str,
    ) -> Result<CurrentInstallationPersonRead, XingshiFormalError> {
        let before = snapshot(inspect);
        let result = governance.try_read_current_installation_person(request);
        assert_eq!(snapshot(inspect), before, "read changed fixture data: {case}");
        result
    }

    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!("channel-identity-person-read-{}-{now}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    println!("isolated verified-person read fixture: {}", root.display());
    let credential = BootstrapCredential::from_secret("e".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut cluster =
        Cluster(PostgresProcessManager::new(&runtime, root.join("cluster"), credential).unwrap());
    cluster.0.start().unwrap();
    let catalog = cluster.0.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new(WORKSPACE).unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    let target = DatabaseTarget::workspace(&key);
    for migrations in [
        job_migration_set().unwrap(),
        xingshi_formal_migration_set().unwrap(),
        beichen_governance_migration_set().unwrap(),
    ] {
        catalog.apply_migrations(&target, &migrations).unwrap();
    }
    let mut inspect = catalog.connect(&target).unwrap();
    let governance = PostgresGovernanceStore::new(catalog.connect(&target).unwrap());
    let formal = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let root_person_id = yichen_xingshi_runtime::new_person_id().unwrap();
    let formal_person_id = "a".repeat(64);
    let native_principal_for_device = |device_id: &str| {
        let mut digest = Sha256::new();
        digest.update(b"yichen.native-device-principal.v1\0");
        digest.update(formal_person_id.as_bytes());
        digest.update(b"\0");
        digest.update(device_id.as_bytes());
        format!("{:x}", digest.finalize())
    };
    let installation_native_principal_id = native_principal_for_device("installation-device");
    let enrolled_native_principal_id = native_principal_for_device("enrolled-device");
    assert_ne!(formal_person_id, installation_native_principal_id);
    assert_ne!(installation_native_principal_id, enrolled_native_principal_id);
    let mut request = ReadCurrentInstallationPersonRequest {
        workspace_id: WORKSPACE.to_owned(),
        host_native_principal_id: installation_native_principal_id.clone(),
        exact_channel: Some(RuntimeIdentityResolveRequest {
            workspace_id: WORKSPACE.to_owned(),
            ingress_domain: "external_channel".to_owned(),
            stable_endpoint: format!("yichen_framework:{}", "d".repeat(32)),
            channel_account_id: formal_person_id.clone(),
        }),
    };
    assert_eq!(
        read_unchanged(&governance, &mut inspect, &request, "missing root")
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::NotFound
    );
    governance
        .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
            yichen_identity_id: installation_native_principal_id.clone(),
            workspace_id: request.workspace_id.clone(),
            person_id: root_person_id.clone(),
            account_name: "isolated-synthetic-account".to_owned(),
            display_name: "Isolated original root".to_owned(),
            credential_record_id: format!("gcred{}", "c".repeat(32)),
            credential_revision: 1,
            expected_governance_revision: 1,
        })
        .unwrap();
    let bootstrapped = read_unchanged(&governance, &mut inspect, &request, "bootstrap native").unwrap();
    assert_eq!(bootstrapped.root.yichen_identity_id, installation_native_principal_id);
    assert_eq!(bootstrapped.root.person_id, root_person_id);
    assert_eq!(bootstrapped.profile.person_id, root_person_id);
    request.host_native_principal_id = enrolled_native_principal_id;
    assert!(read_unchanged(&governance, &mut inspect, &request, "unbound native").is_err());
    let binding_target = governance.native_principal_binding_target(WORKSPACE, &root_person_id).unwrap();
    governance
        .bind_native_principal(&BindNativePrincipalRequest {
            actor_person_id: root_person_id.clone(),
            workspace_id: WORKSPACE.to_owned(),
            target_person_id: root_person_id.clone(),
            native_principal_id: request.host_native_principal_id.clone(),
            expected_relationship_revision: binding_target.relationship_revision,
            expected_governance_revision: binding_target.governance_revision,
        })
        .unwrap();
    let expected_profile = formal.get_relationship_by_person_id(WORKSPACE, &root_person_id).unwrap().unwrap();
    let expected_group = governance.project_group(&expected_profile.permission_group_id).unwrap().unwrap();
    let exact = request.exact_channel.as_ref().unwrap();
    let exact_key = runtime_identity_account_key(
        &exact.ingress_domain,
        &exact.stable_endpoint,
        &exact.channel_account_id,
    )
    .unwrap();
    assert!(formal.resolve_runtime_identity(exact).unwrap().is_none());
    let current = read_unchanged(&governance, &mut inspect, &request, "unresolved exact").unwrap();
    assert_eq!(current.root.person_id, root_person_id);
    assert_ne!(current.root.person_id, formal_person_id);
    assert_eq!(current.root.yichen_identity_id, installation_native_principal_id);
    assert_ne!(current.root.yichen_identity_id, request.host_native_principal_id);
    assert_eq!(current.profile, expected_profile);
    assert_eq!(current.group, expected_group);
    assert_eq!(current.root.governance_revision, current.group.governance_revision);
    assert!(!current.profile.channel_identity_index.contains_key(&exact_key));

    let mut wrong = request.clone();
    wrong.workspace_id = "different-workspace".to_owned();
    wrong.exact_channel.as_mut().unwrap().workspace_id = wrong.workspace_id.clone();
    assert!(read_unchanged(&governance, &mut inspect, &wrong, "wrong workspace").is_err());
    wrong = request.clone();
    wrong.host_native_principal_id = "c".repeat(64);
    assert!(read_unchanged(&governance, &mut inspect, &wrong, "wrong native").is_err());
    wrong = request.clone();
    wrong.exact_channel.as_mut().unwrap().workspace_id = "different-workspace".to_owned();
    assert!(read_unchanged(&governance, &mut inspect, &wrong, "cross-workspace exact").is_err());

    inspect.execute(
        "UPDATE beichen_governance.external_core_admins SET credential_state='locked' WHERE person_id=$1",
        &[&root_person_id],
    ).unwrap();
    assert!(read_unchanged(&governance, &mut inspect, &request, "locked core").is_err());
    inspect.execute(
        "UPDATE beichen_governance.external_core_admins SET credential_state='ready',status='pending' WHERE person_id=$1",
        &[&root_person_id],
    ).unwrap();
    assert!(read_unchanged(&governance, &mut inspect, &request, "inactive core").is_err());
    inspect.execute(
        "UPDATE beichen_governance.external_core_admins SET status='active' WHERE person_id=$1",
        &[&root_person_id],
    ).unwrap();

    let original_index: Value = inspect.query_one(
        "SELECT channel_identity_index_json FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id],
    ).unwrap().get(0);
    let native_key = runtime_identity_account_key(
        "yichen_native", "beichen-global", &request.host_native_principal_id,
    ).unwrap();
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_records SET channel_identity_index_json=channel_identity_index_json-$3::text WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id, &native_key],
    ).unwrap();
    assert!(read_unchanged(&governance, &mut inspect, &request, "damaged native index").is_err());
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_records SET channel_identity_index_json=$3 WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id, &original_index],
    ).unwrap();
    let absent_group = yichen_xingshi_runtime::new_permission_group_id().unwrap();
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_records SET permission_group_id=$3 WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id, &absent_group],
    ).unwrap();
    assert!(read_unchanged(&governance, &mut inspect, &request, "missing group").is_err());
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_records SET permission_group_id=$3 WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id, &expected_profile.permission_group_id],
    ).unwrap();

    // A formal account is not a native device. The current writer must not
    // create this alias without its required same-value native binding.
    let binding_target = governance.native_principal_binding_target(WORKSPACE, &root_person_id).unwrap();
    let before_alias_binding = snapshot(&mut inspect);
    assert_eq!(
        governance.bind_verified_channel_account(&BindVerifiedChannelAccountRequest {
            actor_person_id: root_person_id.clone(),
            workspace_id: WORKSPACE.to_owned(),
            target_person_id: root_person_id.clone(),
            ingress_domain: exact.ingress_domain.clone(),
            stable_endpoint: exact.stable_endpoint.clone(),
            account_id: exact.channel_account_id.clone(),
            nicknames: vec![],
            attributes: BTreeMap::new(),
            expected_relationship_revision: binding_target.relationship_revision,
            expected_governance_revision: binding_target.governance_revision,
        }).unwrap_err().kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    assert_eq!(snapshot(&mut inspect), before_alias_binding);

    // Prepare a pre-existing exact alias without inventing a native(F) binding.
    // The read helper must neither create aliases nor repair conflicting ones.
    let mut alias_channels = expected_profile.channel_identities.clone();
    alias_channels.entry(yichen_xingshi_runtime::channel_identity_group_key(
        &exact.ingress_domain, &exact.stable_endpoint,
    )).or_default().account_ids.push(yichen_xingshi_runtime::ChannelAccountIdentity {
        account_id: exact.channel_account_id.clone(),
        account_key: exact_key.clone(),
        ingress_domain: Some(exact.ingress_domain.clone()),
        stable_endpoint: Some(exact.stable_endpoint.clone()),
    });
    let alias_channels = serde_json::to_value(alias_channels).unwrap();
    let mut fixture_transaction = inspect.transaction().unwrap();
    fixture_transaction.execute(
        "UPDATE yichen_xingshi.relationship_records SET
         channel_identity_index_json=channel_identity_index_json || $3::jsonb,
         channel_identities_json=$4::jsonb WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id, &json!({exact_key.clone():exact.channel_account_id}), &alias_channels],
    ).unwrap();
    fixture_transaction.execute(
        "INSERT INTO yichen_xingshi.relationship_account_bindings
         (workspace_id,account_key,account_value,record_id,person_id,created_at_unix_ms,updated_at_unix_ms)
         VALUES($1,$2,$3,$4,$5,1,1)",
        &[&WORKSPACE, &exact_key, &exact.channel_account_id, &expected_profile.record_id, &root_person_id],
    ).unwrap();
    fixture_transaction.commit().unwrap();
    let resolved = formal.resolve_runtime_identity(exact).unwrap().unwrap();
    let current = read_unchanged(&governance, &mut inspect, &request, "matching exact").unwrap();
    assert_eq!(Some(current.profile.clone()), resolved.person_profile);
    assert_eq!(current.profile.revision, resolved.revision);
    assert_eq!(current.profile.person_id, root_person_id);

    let other_person_id = yichen_xingshi_runtime::new_person_id().unwrap();
    inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_person_identity_registry
         (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms)
         VALUES($1,$2,'current','active',1)",
        &[&WORKSPACE, &other_person_id],
    ).unwrap();
    inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_records
         (workspace_id,record_id,person_id,occurred_week,source_refs_json,revision,
          created_at_unix_ms,updated_at_unix_ms,objective_identity_attributes_json,
          channel_identity_index_json,objective_relationships_json,subjective_relationships_json,
          subjective_affinity,knowledge_and_experiences_json,long_term_summary,
          creation_provenance_kind,creation_bootstrap_ref)
         VALUES($1,$2,$2,'system_bootstrap','[\"synthetic-existing-exact-conflict\"]',1,1,1,
          '{\"real_name\":\"Isolated original root\"}',$3,'[]','[]',0,'[]',
          'Synthetic conflicting existing person','system_bootstrap',repeat('f',64))",
        &[&WORKSPACE, &other_person_id, &json!({exact_key.clone():exact.channel_account_id})],
    ).unwrap();
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_account_bindings SET person_id=$3,record_id=$3 WHERE workspace_id=$1 AND account_key=$2",
        &[&WORKSPACE, &exact_key, &other_person_id],
    ).unwrap();
    assert_eq!(formal.resolve_runtime_identity(exact).unwrap().unwrap().person_id, other_person_id);
    assert_eq!(
        read_unchanged(&governance, &mut inspect, &request, "existing exact conflict")
            .unwrap_err().kind(),
        XingshiFormalErrorKind::Conflict
    );
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_account_bindings SET person_id=$3,record_id=$4 WHERE workspace_id=$1 AND account_key=$2",
        &[&WORKSPACE, &exact_key, &root_person_id, &expected_profile.record_id],
    ).unwrap();
    read_unchanged(&governance, &mut inspect, &request, "restored exact").unwrap();

    // The original registry only permits one-way tombstoning. Exercise this
    // final case without bypassing its trigger or trying to resurrect a PID.
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_person_identity_registry SET lifecycle_status='tombstoned',
         tombstoned_at_unix_ms=created_at_unix_ms WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &root_person_id],
    ).unwrap();
    assert!(read_unchanged(&governance, &mut inspect, &request, "inactive person registry").is_err());
    println!("verified-person read fixture finished; all helper calls preserved bounded table snapshots");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated PostgreSQL cluster"]
fn v1_upgrade_root_profiles_exact_aliases_and_backup_restore_preserve_identity_contracts() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let current = xingshi_formal_migration_set().unwrap();
    assert_eq!(
        current.migrations().iter().map(|migration| migration.version()).collect::<Vec<_>>(),
        vec![1, 2, 3, 4],
        "this v1-to-current fixture must track the registered migration contract",
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!("channel-identity-{}-{now}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let credential = BootstrapCredential::from_secret("e".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut cluster =
        Cluster(PostgresProcessManager::new(&runtime, root.join("cluster"), credential).unwrap());
    cluster.0.start().unwrap();
    let catalog = cluster.0.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new("c".repeat(32)).unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog
        .apply_migrations(&target, &job_migration_set().unwrap())
        .unwrap();
    let v1 = MigrationSet::new(
        current.module().clone(),
        vec![current.migrations()[0].clone()],
    )
    .unwrap();
    catalog.apply_migrations(&target, &v1).unwrap();
    let mut inspect = catalog.connect(&target).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_person_identity_registry
        (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms) VALUES($1,'PID_LEGACY','current','active',1)", &[&WORKSPACE]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_records
        (workspace_id,record_id,person_id,occurred_week,source_refs_json,revision,created_at_unix_ms,updated_at_unix_ms,
         objective_identity_attributes_json,channel_identity_index_json,objective_relationships_json,subjective_relationships_json,
         subjective_affinity,knowledge_and_experiences_json,long_term_summary,creation_provenance_kind,creation_bootstrap_ref)
        VALUES($1,'PID_LEGACY','PID_LEGACY','system_bootstrap','[\"trusted-legacy-source\"]',1,1,1,
         '{\"real_name\":\"Confirmed Human Name\",\"gender\":\"confirmed\"}','{\"legacy_key\":\"legacy-id\"}','[]','[]',0,'[]',
         'Confirmed legacy person.','system_bootstrap',repeat('a',64))", &[&WORKSPACE]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_account_bindings
        (workspace_id,account_key,account_value,record_id,person_id,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,'legacy_key','legacy-id','PID_LEGACY','PID_LEGACY',1,1)", &[&WORKSPACE]).unwrap();
    let migration = catalog
        .apply_migrations(&target, &current)
        .expect("v1 checksum preserved and all current migrations applied");
    assert_eq!(migration.previous_version, 1);
    assert_eq!(migration.current_version, 4);
    assert_eq!(migration.applied_versions, vec![2, 3, 4]);
    let repeated = catalog
        .apply_migrations(&target, &current)
        .expect("current migrations are idempotent");
    assert_eq!(repeated.previous_version, 4);
    assert_eq!(repeated.current_version, 4);
    assert!(repeated.applied_versions.is_empty());
    catalog
        .apply_migrations(&target, &beichen_governance_migration_set().unwrap())
        .unwrap();
    let legacy = inspect.query_one("SELECT objective_identity_attributes_json,channel_identities_json FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id='PID_LEGACY'", &[&WORKSPACE]).unwrap();
    assert_eq!(
        legacy.get::<_, Value>(0),
        json!({"real_name":"Confirmed Human Name","gender":"confirmed"})
    );
    assert_eq!(
        legacy.get::<_, Value>(1)["unclassified"]["account_ids"][0]["account_id"],
        "legacy-id"
    );
    let mut governance_client = catalog.connect(&target).unwrap();
    governance_client
        .batch_execute("SET application_name='channel-identity-governance-lock'")
        .unwrap();
    let governance = Arc::new(PostgresGovernanceStore::new(governance_client));
    let mut formal_client = catalog.connect(&target).unwrap();
    formal_client
        .batch_execute("SET application_name='channel-identity-formal-lock'")
        .unwrap();
    let store = Arc::new(PostgresXingshiFormalStore::new(formal_client));
    let native_id = "a".repeat(64);
    let bootstrap = BootstrapInstallationRootRequest {
        yichen_identity_id: native_id.clone(),
        workspace_id: WORKSPACE.to_owned(),
        person_id: ROOT_PERSON.to_owned(),
        account_name: "login-name".to_owned(),
        display_name: "Reference Nickname".to_owned(),
        credential_record_id: format!("gcred{}", "b".repeat(32)),
        credential_revision: 1,
        expected_governance_revision: 1,
    };
    governance
        .bind_installation_root_and_bootstrap(&bootstrap)
        .unwrap();
    let person = store
        .get_relationship_by_person_id(WORKSPACE, ROOT_PERSON)
        .unwrap()
        .unwrap();
    assert!(person.objective_identity_attributes.is_empty());
    assert_eq!(
        person.channel_identities["yichen"].account_ids[0].account_id,
        native_id
    );
    assert_eq!(
        person.channel_identities["yichen"].nicknames,
        vec!["Reference Nickname"]
    );
    assert_eq!(
        person.channel_identities["yichen"].attributes["account_name"],
        vec!["login-name"]
    );
    let endpoint = format!("yichen_framework:{}", "d".repeat(32));
    let account_id = "f".repeat(32);
    let binding_target = governance
        .native_principal_binding_target(WORKSPACE, ROOT_PERSON)
        .unwrap();
    let mut alias = BindVerifiedChannelAccountRequest {
        actor_person_id: ROOT_PERSON.to_owned(),
        target_person_id: ROOT_PERSON.to_owned(),
        workspace_id: WORKSPACE.to_owned(),
        ingress_domain: "external_channel".to_owned(),
        stable_endpoint: endpoint.clone(),
        account_id: account_id.clone(),
        nicknames: vec![
            "Reference Nickname".to_owned(),
            "Another Nickname".to_owned(),
        ],
        attributes: BTreeMap::from([("avatar".to_owned(), vec!["asset://avatar".to_owned()])]),
        expected_relationship_revision: binding_target.relationship_revision,
        expected_governance_revision: binding_target.governance_revision,
    };
    let receipt = governance.bind_verified_channel_account(&alias).unwrap();
    alias.expected_relationship_revision = receipt.relationship_revision;
    alias.expected_governance_revision = receipt.governance_revision;
    assert_eq!(
        governance.bind_verified_channel_account(&alias).unwrap(),
        receipt
    );
    let resolve = RuntimeIdentityResolveRequest {
        workspace_id: WORKSPACE.to_owned(),
        ingress_domain: "external_channel".to_owned(),
        stable_endpoint: endpoint.clone(),
        channel_account_id: account_id.clone(),
    };
    assert_eq!(
        store
            .resolve_runtime_identity(&resolve)
            .unwrap()
            .unwrap()
            .person_id,
        ROOT_PERSON
    );
    let mut nickname_lookup = resolve.clone();
    nickname_lookup.channel_account_id = "Reference Nickname".to_owned();
    assert!(
        store
            .resolve_runtime_identity(&nickname_lookup)
            .unwrap()
            .is_none()
    );
    let mut wrong_endpoint = resolve.clone();
    wrong_endpoint.stable_endpoint = format!("yichen_framework:{}", "e".repeat(32));
    assert!(
        store
            .resolve_runtime_identity(&wrong_endpoint)
            .unwrap()
            .is_none()
    );
    alias.account_id = "9".repeat(64);
    assert_eq!(
        governance
            .bind_verified_channel_account(&alias)
            .expect_err("unknown native principal cannot be enrolled by assertion")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    alias.account_id = native_id.clone();
    let personal_receipt = governance
        .bind_verified_channel_account(&alias)
        .expect("already exact bound native64 personal alias");
    let personal = RuntimeIdentityResolveRequest {
        channel_account_id: native_id,
        ..resolve.clone()
    };
    assert_eq!(
        store
            .resolve_runtime_identity(&personal)
            .unwrap()
            .unwrap()
            .person_id,
        ROOT_PERSON
    );
    alias.account_id = account_id.clone();
    alias.expected_relationship_revision = personal_receipt.relationship_revision;
    alias.expected_governance_revision = personal_receipt.governance_revision;
    // A different person's matching display name must never acquire the account.
    inspect.execute("UPDATE yichen_xingshi.relationship_account_bindings SET person_id='PID_LEGACY',record_id='PID_LEGACY' WHERE workspace_id=$1 AND account_key=$2", &[&WORKSPACE, &receipt.account_key]).unwrap();
    assert_eq!(
        governance
            .bind_verified_channel_account(&alias)
            .expect_err("conflicting ownership is fail closed")
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    inspect.execute("UPDATE yichen_xingshi.relationship_account_bindings SET person_id=$3,record_id=$3 WHERE workspace_id=$1 AND account_key=$2", &[&WORKSPACE, &receipt.account_key, &ROOT_PERSON]).unwrap();
    let person = store
        .get_relationship_by_person_id(WORKSPACE, ROOT_PERSON)
        .unwrap()
        .unwrap();
    assert_eq!(person.channel_identities["yichen"].account_ids.len(), 3);
    assert!(person.objective_identity_attributes.is_empty());
    exercise_bounded_alias_operations(
        &catalog,
        &target,
        &governance,
        &store,
        &resolve,
        &alias,
        &bootstrap.yichen_identity_id,
    );
    let modified_at: i64 = inspect.query_one("SELECT updated_at_unix_ms FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE, &ROOT_PERSON]).unwrap().get(0);
    store
        .mutate_business(
            WORKSPACE,
            "channel-objective-fixture",
            &BusinessMutationRequest {
                dataset: "relationship_records".to_owned(),
                action: "update".to_owned(),
                record_id: None,
                person_id: Some(ROOT_PERSON.to_owned()),
                expected_revision: None,
                expected_modified_at_unix_ms: Some(modified_at as u64),
                payload: Some(
                    json!({"objective_identity_attributes":{"real_name":"Confirmed Name"}}),
                ),
                reason: "Confirmed objective identity supplied by fixture".to_owned(),
                source_refs: vec!["20260930-010203004+0800-000000001A".to_owned()],
            },
        )
        .expect("real objective data can be supplied explicitly");
    governance
        .bind_installation_root_and_bootstrap(&bootstrap)
        .expect("authenticated restart preserves manually entered objective data");
    let snapshot = store
        .get_relationship_by_person_id(WORKSPACE, ROOT_PERSON)
        .unwrap()
        .unwrap();
    assert_eq!(
        snapshot.objective_identity_attributes["real_name"],
        "Confirmed Name"
    );

    inspect.execute("INSERT INTO yichen_xingshi.formal_runs
        (run_id,job_id,workspace_id,task_kind,period_key,generation,trigger_kind,status,timezone_name,window_start_unix_ms,window_end_exclusive_unix_ms,
         graph_id,graph_hash,binding_version,prompt_bundle_hash,output_contract_version,route_json,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES('channel-backup-run','channel-backup-job',$1,'monthly_backup','2026-09',1,'manual','running','Asia/Hong_Kong',1000,2000,
         'graph',repeat('a',64),1,repeat('b',64),1,'{}',1,1000,2000)", &[&WORKSPACE]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.formal_steps
        (run_id,step_id,step_kind,status,attempt,input_sha256,input_artifact_refs_json,started_at_unix_ms,finished_at_unix_ms)
        VALUES('channel-backup-run','preflight','preflight','completed',1,repeat('a',64),'[]',1000,1001),
        ('channel-backup-run','backup','backup','running',1,repeat('a',64),'[]',1001,NULL)", &[]).unwrap();
    let backup_root = root.join("backups");
    let direct_person = store.mutate_business(WORKSPACE, "synthetic-unbound-person", &BusinessMutationRequest {
        dataset:"relationship_records".to_owned(),action:"create".to_owned(),record_id:None,
        person_id:None,expected_revision:None,expected_modified_at_unix_ms:None,
        payload:Some(json!({"objective_identity_attributes":{},"channel_identities":[],
            "objective_relationships":[],"subjective_relationships":[],"subjective_affinity":0,
            "knowledge_and_experiences":[],"long_term_summary":"Synthetic contact without a channel account.","occurred_week":"2026-W40"})),
        reason:"Synthetic direct creation backup roundtrip".to_owned(),source_refs:vec!["synthetic:person-source".to_owned()],
    }).expect("direct unbound person before backup");
    let backup =
        XingshiJsonlBackupService::new(catalog.connect(&target).unwrap(), &backup_root, "0.1.0")
            .unwrap();
    let request = BackupRequest {
        backup_id: "xbackup_channel_identity".to_owned(),
        run_id: "channel-backup-run".to_owned(),
        workspace_id: WORKSPACE.to_owned(),
        period_key: "2026-09".to_owned(),
        created_at_unix_ms: now + 2,
    };
    let backup_receipt = backup
        .create_backup(request.clone())
        .expect("typed channel metadata exported in full backup");
    let restore_key = WorkspaceDatabaseKey::new("7".repeat(32)).unwrap();
    catalog.ensure_workspace_database(&restore_key).unwrap();
    let restored_target = DatabaseTarget::workspace(&restore_key);
    catalog
        .apply_migrations(&restored_target, &job_migration_set().unwrap())
        .unwrap();
    catalog
        .apply_migrations(&restored_target, &current)
        .unwrap();
    catalog
        .apply_migrations(
            &restored_target,
            &beichen_governance_migration_set().unwrap(),
        )
        .unwrap();
    let restore = XingshiJsonlBackupService::new(
        catalog.connect(&restored_target).unwrap(),
        &backup_root,
        "0.1.0",
    )
    .unwrap();
    restore
        .restore_backup_offline(XingshiOfflineRestoreRequest {
            restore_id: "channel-identity-restore".to_owned(),
            backup: request,
            expected_manifest_sha256: backup_receipt.manifest_sha256,
            offline_fence_id: "isolated-no-workers".to_owned(),
            mode: XingshiRestoreMode::RequireEmpty,
            restored_at_unix_ms: now + 3,
        })
        .expect("offline snapshot restore retains scoped metadata");
    let restored = PostgresXingshiFormalStore::new(catalog.connect(&restored_target).unwrap());
    assert!(restored.get_relationship_by_person_id(WORKSPACE,direct_person.person_id.as_deref().unwrap()).unwrap().is_some());
    let direct_row = catalog.connect(&restored_target).unwrap().query_one(
        "SELECT creation_provenance_kind,channel_identity_index_json FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE,&direct_person.person_id.as_deref().unwrap()],
    ).expect("direct person survives offline restore and derived rebuild");
    assert_eq!(direct_row.get::<_,String>(0),"direct_business");
    assert_eq!(direct_row.get::<_,Value>(1),json!({}));
    assert_eq!(
        restored
            .get_relationship_by_person_id(WORKSPACE, ROOT_PERSON)
            .unwrap()
            .unwrap(),
        snapshot
    );
    assert_eq!(
        restored
            .resolve_runtime_identity(&resolve)
            .unwrap()
            .unwrap()
            .person_id,
        ROOT_PERSON
    );
    for case in 1..=3 {
        exercise_bootstrap_repair_provenance(&catalog, &v1, &current, case);
    }
    drop(restored);
    drop(restore);
    drop(backup);
    drop(inspect);
    drop(store);
    drop(governance);
    drop(catalog);
    drop(cluster);
    fs::remove_dir_all(root).expect("remove only freshly created isolated test cluster");
}

fn wait_for_database_lock(inspect: &mut Client, application: &str) {
    let start = Instant::now();
    loop {
        let waiting: bool = inspect.query_one("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE application_name=$1 AND wait_event_type='Lock')", &[&application]).unwrap().get(0);
        if waiting {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "normal operation entered the intended database lock"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn exercise_bounded_alias_operations(
    catalog: &PostgresDatabaseCatalog<'_>,
    target: &DatabaseTarget,
    governance: &Arc<PostgresGovernanceStore>,
    store: &Arc<PostgresXingshiFormalStore>,
    resolve: &RuntimeIdentityResolveRequest,
    alias: &BindVerifiedChannelAccountRequest,
    native_id: &str,
) {
    let mut blocker = catalog.connect(target).unwrap();
    let mut probe = catalog.connect(target).unwrap();
    let mut table_lock = blocker.transaction().unwrap();
    table_lock
        .batch_execute("LOCK TABLE yichen_xingshi.relationship_records IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let normal_store = Arc::clone(store);
    let normal_request = resolve.clone();
    let normal_read = thread::spawn(move || normal_store.resolve_runtime_identity(&normal_request));
    wait_for_database_lock(&mut probe, "channel-identity-formal-lock");
    let start = Instant::now();
    assert_eq!(
        store
            .try_resolve_runtime_identity(resolve)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::StorageUnavailable
    );
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "busy Rust client is never queued by low-priority alias reads"
    );
    let normal_governance = Arc::clone(governance);
    let normal_target = thread::spawn(move || {
        normal_governance.native_principal_binding_target(WORKSPACE, ROOT_PERSON)
    });
    wait_for_database_lock(&mut probe, "channel-identity-governance-lock");
    assert_eq!(
        governance
            .try_installation_root_binding()
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::StorageUnavailable
    );
    assert_eq!(
        governance
            .try_native_principal_binding_target(WORKSPACE, ROOT_PERSON)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::StorageUnavailable
    );
    assert_eq!(
        governance
            .bind_verified_channel_account(alias)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::StorageUnavailable
    );
    let native_request = BindNativePrincipalRequest {
        actor_person_id: ROOT_PERSON.to_owned(),
        target_person_id: ROOT_PERSON.to_owned(),
        workspace_id: WORKSPACE.to_owned(),
        native_principal_id: native_id.to_owned(),
        expected_relationship_revision: alias.expected_relationship_revision,
        expected_governance_revision: alias.expected_governance_revision,
    };
    assert_eq!(
        governance
            .try_bind_native_principal(&native_request)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::StorageUnavailable
    );
    table_lock.commit().unwrap();
    assert!(normal_read.join().unwrap().unwrap().is_some());
    let fresh = normal_target.join().unwrap().unwrap();
    let alias = BindVerifiedChannelAccountRequest {
        expected_relationship_revision: fresh.relationship_revision,
        expected_governance_revision: fresh.governance_revision,
        ..alias.clone()
    };
    let native_request = BindNativePrincipalRequest {
        expected_relationship_revision: fresh.relationship_revision,
        expected_governance_revision: fresh.governance_revision,
        ..native_request
    };
    let mut row_lock = blocker.transaction().unwrap();
    row_lock.query_one("SELECT person_id FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2 FOR UPDATE", &[&WORKSPACE, &ROOT_PERSON]).unwrap();
    let start = Instant::now();
    assert_eq!(
        governance
            .bind_verified_channel_account(&alias)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::StorageUnavailable
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "alias SQL lock deadline is bounded"
    );
    let normal_governance = Arc::clone(governance);
    let normal_bind =
        thread::spawn(move || normal_governance.bind_native_principal(&native_request));
    wait_for_database_lock(&mut probe, "channel-identity-governance-lock");
    thread::sleep(Duration::from_millis(250));
    assert!(
        !normal_bind.is_finished(),
        "SET LOCAL alias lock timeout must not leak into ordinary writers"
    );
    row_lock.commit().unwrap();
    normal_bind.join().unwrap().unwrap();
    assert!(
        store
            .try_resolve_runtime_identity(resolve)
            .unwrap()
            .is_some()
    );
    assert!(
        governance
            .try_installation_root_binding()
            .unwrap()
            .is_some()
    );
    governance
        .try_native_principal_binding_target(WORKSPACE, ROOT_PERSON)
        .unwrap();
}

fn hash_fields(fields: &[&str]) -> String {
    let mut digest = Sha256::new();
    for field in fields {
        digest.update(field.as_bytes());
        digest.update([0]);
    }
    format!("{:x}", digest.finalize())
}

fn exercise_bootstrap_repair_provenance(
    catalog: &PostgresDatabaseCatalog<'_>,
    v1: &MigrationSet,
    current: &MigrationSet,
    case: u8,
) {
    let workspace = format!("{case:032x}");
    let key = WorkspaceDatabaseKey::new(&workspace).unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog.apply_migrations(&target, v1).unwrap();
    let mut inspect = catalog.connect(&target).unwrap();
    let request = BootstrapInstallationRootRequest {
        workspace_id: workspace.clone(),
        person_id: "PID_OLD_ROOT".to_owned(),
        yichen_identity_id: "a".repeat(64),
        account_name: "account".to_owned(),
        display_name: "Generated Nickname".to_owned(),
        credential_record_id: format!("gcred{}", "c".repeat(32)),
        credential_revision: 1,
        expected_governance_revision: 2,
    };
    let bootstrap_ref = hash_fields(&[
        "beichen.installation-root.system-bootstrap.v1",
        &workspace,
        &request.person_id,
        &request.yichen_identity_id,
        &request.credential_record_id,
    ]);
    let generated = json!({"real_name":request.display_name,"objective_identity":request.display_name,
        "account_name":request.account_name,"display_name":request.display_name,"yichen_native_principal_id":request.yichen_identity_id});
    let account_key = runtime_identity_account_key(
        "yichen_native",
        "beichen-global",
        &request.yichen_identity_id,
    )
    .unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_person_identity_registry
        (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms) VALUES($1,$2,'current','active',100)", &[&workspace, &request.person_id]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_records
        (workspace_id,record_id,person_id,occurred_week,source_refs_json,revision,created_at_unix_ms,updated_at_unix_ms,
         objective_identity_attributes_json,channel_identity_index_json,objective_relationships_json,subjective_relationships_json,
         subjective_affinity,knowledge_and_experiences_json,long_term_summary,permission_group_id,creation_provenance_kind,creation_bootstrap_ref)
        VALUES($1,$2,$2,'system_bootstrap',$3,100,100,100,$4,$5,'[]','[]',0,'[]','Generated bootstrap root',$6,'system_bootstrap',$7)",
        &[&workspace, &request.person_id, &json!([format!("system_bootstrap:{bootstrap_ref}")]), &generated,
          &json!({account_key.clone():request.yichen_identity_id}), &CORE_ADMIN_GROUP_ID, &bootstrap_ref]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.relationship_account_bindings
        (workspace_id,account_key,account_value,record_id,person_id,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,$2,$3,$4,$4,100,100)", &[&workspace, &account_key, &request.yichen_identity_id, &request.person_id]).unwrap();
    catalog.apply_migrations(&target, current).unwrap();
    catalog
        .apply_migrations(&target, &beichen_governance_migration_set().unwrap())
        .unwrap();
    inspect.execute("INSERT INTO beichen_governance.installation_root_binding (singleton,yichen_identity_id,workspace_id,person_id,bound_at)
        VALUES(true,$1,$2,$3,now())", &[&request.yichen_identity_id, &workspace, &request.person_id]).unwrap();
    inspect.execute("INSERT INTO beichen_governance.external_core_admins
        (identity_person_id,person_id,status,credential_state,credential_record_id,credential_revision,record_revision,created_at,updated_at)
        VALUES($1,$2,'active','ready',$3,1,1,now(),now())", &[&request.yichen_identity_id, &request.person_id, &request.credential_record_id]).unwrap();
    inspect
        .execute(
            "UPDATE beichen_governance.governance_state SET revision=2 WHERE singleton",
            &[],
        )
        .unwrap();
    let governance = PostgresGovernanceStore::new(catalog.connect(&target).unwrap());
    let formal = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let current_target = governance
        .native_principal_binding_target(&workspace, &request.person_id)
        .unwrap();
    governance
        .bind_native_principal(&BindNativePrincipalRequest {
            workspace_id: workspace.clone(),
            actor_person_id: request.person_id.clone(),
            target_person_id: request.person_id.clone(),
            native_principal_id: "b".repeat(64),
            expected_relationship_revision: current_target.relationship_revision,
            expected_governance_revision: current_target.governance_revision,
        })
        .unwrap();
    let expected = match case {
        1 => BootstrapObjectiveRepairDisposition::VerifiedGeneratedValues,
        2 => {
            let modified: i64 = inspect.query_one("SELECT updated_at_unix_ms FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2", &[&workspace, &request.person_id]).unwrap().get(0);
            formal.mutate_business(&workspace, "same-value-objective-confirmation", &BusinessMutationRequest {
                dataset: "relationship_records".to_owned(), action: "update".to_owned(), record_id: None, person_id: Some(request.person_id.clone()),
                expected_revision: None, expected_modified_at_unix_ms: Some(modified as u64),
                payload: Some(json!({"objective_identity_attributes":{"real_name":request.display_name}})),
                reason: "Explicitly confirm the same real name".to_owned(), source_refs: vec!["20260930-010203004+0800-000000001A".to_owned()],
            }).unwrap();
            BootstrapObjectiveRepairDisposition::ExplicitObjectiveWrite
        }
        3 => {
            inspect.execute("DELETE FROM yichen_xingshi.backup_change_ledger WHERE workspace_id=$1 AND table_name='relationship_records' AND operation='insert'", &[&workspace]).unwrap();
            BootstrapObjectiveRepairDisposition::GenesisUnavailable
        }
        _ => unreachable!(),
    };
    assert_eq!(
        governance
            .bootstrap_objective_repair_disposition(&request)
            .unwrap(),
        expected
    );
    governance
        .bind_installation_root_and_bootstrap(&request)
        .unwrap();
    let repaired = formal
        .get_relationship_by_person_id(&workspace, &request.person_id)
        .unwrap()
        .unwrap();
    if case == 1 {
        assert!(repaired.objective_identity_attributes.is_empty());
    } else {
        assert_eq!(json!(repaired.objective_identity_attributes), generated);
    }
    assert_eq!(
        repaired.channel_identity_index.len(),
        2,
        "objective repair never erases exact native account authority"
    );
    assert_eq!(repaired.permission_group_id, CORE_ADMIN_GROUP_ID);
}
