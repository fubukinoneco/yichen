//! Isolated native-principal -> formal person -> password receipt -> business save.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use yichen_identity::{
    GovernanceCredentialError, GovernanceCredentialErrorKind, GovernanceCredentialHost,
    GovernanceVoteDecision, ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, ReauthPurpose, ReauthReceiptRequest, SecretBytes, SecretInput,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BootstrapInstallationRootRequest, BusinessMutationRequest,
    FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE, FormalBusinessSaveRequest, PostgresGovernanceStore,
    PostgresXingshiFormalStore, RuntimeIdentityResolveRequest, VerifiedFormalBusinessSaveReauth,
    YICHEN_NATIVE_INGRESS_DOMAIN, beichen_governance_migration_set,
    formal_business_save_candidate_sha256, xingshi_formal_migration_set,
};

const WORKSPACE: &str = "workspace-business-save-identity";
const PERSON: &str = "PID_SAVE_ROOT";
const PASSWORD: &str = "isolated fixture password, never a user password";

#[derive(Default)]
struct Secrets(Mutex<BTreeMap<String, Vec<u8>>>);
impl ProtectedSecretStore for Secrets {
    fn store_new(
        &self,
        key: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().expect("test secret store lock");
        if values.contains_key(key.as_str()) {
            return Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::AlreadyExists,
            ));
        }
        values.insert(key.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn load(&self, key: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        let values = self.0.lock().expect("test secret store lock");
        let value = values.get(key.as_str()).ok_or_else(|| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
        })?;
        SecretBytes::from_bytes(value.clone()).map_err(|_| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
        })
    }
    fn delete(&self, key: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0
            .lock()
            .expect("test secret store lock")
            .remove(key.as_str())
            .map(|_| ())
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
    }
}
struct Cluster(PostgresProcessManager);
impl Drop for Cluster {
    fn drop(&mut self) {
        self.0
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated cluster");
    }
}
fn password(value: &str) -> SecretInput {
    SecretInput::from_utf8(value.to_owned()).expect("fixture password input")
}
fn signed(
    host: &GovernanceCredentialHost,
    request: &FormalBusinessSaveRequest,
) -> VerifiedFormalBusinessSaveReauth {
    let hash = formal_business_save_candidate_sha256(request).expect("candidate");
    let receipt_request = ReauthReceiptRequest::new(
        &request.actor_person_id,
        format!("bizsave:{}", &hash[..32]),
        &hash,
        ReauthPurpose::BusinessPrivilegedSave,
        GovernanceVoteDecision::Yes,
        request.now_unix_ms,
    )
    .expect("business save reauthentication request");
    assert!(
        host.verify_and_issue(&password("wrong fixture password"), &receipt_request)
            .is_err()
    );
    let raw = host
        .verify_and_issue(&password(PASSWORD), &receipt_request)
        .expect("password verified");
    raw.verify(&host.public_signing_key(), request.now_unix_ms)
        .expect("signature verified");
    VerifiedFormalBusinessSaveReauth {
        receipt_id: raw.receipt_id().to_owned(),
        actor_person_id: raw.voter_person_id().to_owned(),
        proposal_id: raw.proposal_id().to_owned(),
        candidate_sha256: raw.proposal_hash().to_owned(),
        purpose: FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".into(),
        credential_revision: raw.credential_revision(),
        issued_at_unix_ms: raw.issued_at_unix_ms(),
        expires_at_unix_ms: raw.expires_at_unix_ms(),
        authentication_source: Default::default(),
    }
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates only a new isolated PostgreSQL cluster"]
fn mapped_person_password_save_and_qq_channel_identity_are_consistent() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!("business-save-identity-{}", std::process::id()));
    fs::create_dir_all(&root).expect("isolated cluster root");
    let root = root.canonicalize().expect("canonical cluster root");
    let credential =
        BootstrapCredential::from_secret("e".repeat(64)).expect("fixture database credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("isolated cluster initializer")
        .initialize(&credential)
        .expect("initialize isolated cluster");
    let mut cluster = Cluster(
        PostgresProcessManager::new(&runtime, root.join("cluster"), credential)
            .expect("isolated cluster manager"),
    );
    cluster.0.start().expect("start isolated cluster");
    let catalog = cluster
        .0
        .database_catalog()
        .expect("isolated database catalog");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("workspace database key");
    catalog
        .ensure_workspace_database(&key)
        .expect("provision workspace database");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migration set"),
        )
        .expect("apply formal migrations");
    catalog
        .apply_migrations(
            &target,
            &beichen_governance_migration_set().expect("governance migration set"),
        )
        .expect("apply governance migrations");
    let store =
        PostgresXingshiFormalStore::new(catalog.connect(&target).expect("formal store connection"));
    let governance = PostgresGovernanceStore::new(
        catalog
            .connect(&target)
            .expect("governance store connection"),
    );
    let mut inspect = catalog.connect(&target).expect("inspection connection");
    let native_id = "a".repeat(64);
    let host = GovernanceCredentialHost::load_or_create(Arc::new(Secrets::default()), [])
        .expect("fixture credential host");
    host.register_persisted(PERSON, &password(PASSWORD), |_, next| {
        governance
            .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                yichen_identity_id: native_id.clone(),
                workspace_id: WORKSPACE.into(),
                person_id: PERSON.into(),
                account_name: "save-fixture".into(),
                display_name: "Save Fixture".into(),
                credential_record_id: next.credential_id().into(),
                credential_revision: next.credential_revision(),
                expected_governance_revision: 1,
            })
            .map(|_| ())
            .map_err(|_| {
                GovernanceCredentialError::new(GovernanceCredentialErrorKind::SecretUnavailable)
            })
    })
    .expect("register persisted fixture identity");
    let identity = store
        .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: WORKSPACE.into(),
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.into(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.into(),
            channel_account_id: native_id.clone(),
        })
        .expect("resolve native runtime identity")
        .expect("native binding");
    assert_eq!(identity.person_id, PERSON);
    assert_ne!(identity.person_id, native_id);
    let row: Value = inspect.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND record_id=$2", &[&WORKSPACE, &PERSON]).expect("original relationship row").get(0);
    let save = FormalBusinessSaveRequest {
        workspace_id: WORKSPACE.into(),
        actor_person_id: identity.person_id,
        mutation_id: "protected-relationship-save".into(),
        now_unix_ms: 1_800_000_000_000,
        mutation: BusinessMutationRequest {
            dataset: "relationship_records".into(),
            action: "update".into(),
            record_id: None,
            person_id: Some(PERSON.into()),
            expected_revision: None,
            expected_modified_at_unix_ms: Some(
                row["revision"]
                    .as_u64()
                    .expect("relationship revision")
                    .max(
                        row["updated_at_unix_ms"]
                            .as_u64()
                            .expect("relationship update timestamp"),
                    ),
            ),
            payload: Some(
                json!({"objective_identity_attributes":{"real_name":"Save Fixture Updated"},
                "channel_identities":[{"action":"upsert","ingress_domain":"external_channel","stable_endpoint":"qq:30003","channel_account_id":"20001"}]}),
            ),
            reason: "Human UI save".into(),
            source_refs: vec!["acceptance:human-save".into()],
        },
    };
    let receipt = signed(&host, &save);
    let mut wrong_actor = save.clone();
    wrong_actor.actor_person_id = native_id;
    assert!(
        store
            .save_business_with_reauth(&wrong_actor, &receipt)
            .is_err()
    );
    protected_upper_business_management(&store, &mut inspect, &host, &save);
    let result = store
        .save_business_with_reauth(&save, &receipt)
        .expect("protected save");
    assert_eq!(result.receipt.disposition, "updated");
    assert_eq!(
        store
            .save_business_with_reauth(&save, &receipt)
            .expect("idempotent protected save replay")
            .receipt,
        result.receipt
    );
    let updated: Value = inspect.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND record_id=$2", &[&WORKSPACE, &PERSON]).expect("updated relationship row").get(0);
    assert_eq!(
        updated["objective_identity_attributes_json"]["real_name"],
        "Save Fixture Updated"
    );
    assert!(
        updated["objective_identity_attributes_json"]
            .get("qq")
            .is_none()
    );
    let qq = store
        .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: WORKSPACE.into(),
            ingress_domain: "external_channel".into(),
            stable_endpoint: "qq:30003".into(),
            channel_account_id: "20001".into(),
        })
        .expect("resolve QQ runtime identity")
        .expect("QQ channel indexed");
    assert_eq!(qq.person_id, PERSON);
    let other = FormalBusinessSaveRequest {
        mutation_id: "protected-cognition-save".into(),
        mutation: BusinessMutationRequest {
            dataset: "cognition_records".into(),
            action: "create".into(),
            record_id: None,
            person_id: None,
            expected_revision: None,
            expected_modified_at_unix_ms: None,
            payload: Some(
                json!({"content":"Offline protected cognition","short_summary":"fixture","domain":"testing","action_hint":"retain","score":50}),
            ),
            reason: "Human UI save".into(),
            source_refs: vec!["acceptance:human-save".into()],
        },
        ..save.clone()
    };
    let other_receipt = signed(&host, &other);
    assert_eq!(
        store
            .save_business_with_reauth(&other, &other_receipt)
            .expect("create protected cognition")
            .receipt
            .disposition,
        "created"
    );
    let mut changed = other.clone();
    changed.mutation.payload = Some(json!({"content":"tampered"}));
    assert!(
        store
            .save_business_with_reauth(&changed, &other_receipt)
            .is_err()
    );
    println!(
        "native principal != PID; correct password/signature accepted; wrong password/actor/tampered candidate rejected; relationship updated and QQ resolves through channel index; cognition created; same save replay idempotent"
    );
}

fn protected_upper_business_management(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
    host: &GovernanceCredentialHost,
    template: &FormalBusinessSaveRequest,
) {
    inspect.execute(
        "INSERT INTO yichen_xingshi.formal_runs
         (run_id,job_id,workspace_id,task_kind,period_key,generation,trigger_kind,status,timezone_name,
          window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,binding_version,
          prompt_bundle_hash,output_contract_version,route_json,revision,created_at_unix_ms,updated_at_unix_ms)
         VALUES('human-source-run','human-source-job',$1,'weekly_journal','2026-W35',1,'manual',
                'completed','UTC',1000,2000,'graph',repeat('a',64),1,repeat('b',64),1,'{}',1,1000,2000)",
        &[&WORKSPACE],
    ).unwrap();
    for (dataset, table, id_column, content, terminal) in [
        ("event_records", "event_records", "record_id", json!({"summary":"protected formal event", "occurred_week":"2026-W35"}), "delete"),
        ("cognition_records", "cognition_records", "cognition_id", json!({"content":"protected current cognition", "short_summary":"fixture", "domain":"testing", "action_hint":"retain"}), "retire"),
        ("temporary_knowledge", "temporary_knowledge_records", "knowledge_id", json!({"content":"protected knowledge"}), "delete"),
        ("social_organizations", "social_organizations", "organization_id", json!({"organization_kind":"group","title":"protected organization"}), "delete"),
        ("weekly_journals", "weekly_journals", "journal_id", json!({"title":"protected week","content":"weekly body","period_start":"2026-08-24","period_end":"2026-08-30"}), "delete"),
        ("monthly_journals", "monthly_journals", "journal_id", json!({"title":"protected month","content":"monthly body","period_start":"2026-08-01","period_end":"2026-08-31"}), "delete"),
        ("yearly_journals", "yearly_journals", "journal_id", json!({"title":"protected year","content":"yearly body","period_start":"2026-01-01","period_end":"2026-12-31"}), "delete"),
    ] {
        let mut candidate = template.clone();
        candidate.mutation_id = format!("human-{dataset}-create");
        candidate.mutation = BusinessMutationRequest {
            dataset: dataset.into(), action:"create".into(), record_id:None, person_id:None,
            expected_revision:None, expected_modified_at_unix_ms:None, payload:Some(content.clone()),
            reason:"protected upper-business management".into(), source_refs:vec!["acceptance:human-source".into()],
        };
        let created = store.save_business_with_reauth(&candidate, &signed(host, &candidate)).unwrap().receipt;
        let target = format!("preexisting-human-{dataset}");
        inspect.execute(&format!(
            "INSERT INTO yichen_xingshi.{table} SELECT (jsonb_populate_record(NULL::yichen_xingshi.{table},
             to_jsonb(source) || jsonb_build_object('{id_column}', $3::text))).*
             FROM yichen_xingshi.{table} source WHERE workspace_id=$1 AND {id_column}=$2"),
            &[&WORKSPACE, &created.record_id, &target],
        ).unwrap();
        if dataset == "event_records" || dataset.ends_with("_journals") {
            inspect.execute(&format!("UPDATE yichen_xingshi.{table} SET origin_run_id='human-source-run',
                origin_step_id=$3 {} WHERE workspace_id=$1 AND {id_column}=$2",
                if dataset == "event_records" {", origin_item_index=0"} else {""}),
                &[&WORKSPACE, &target, &dataset],
            ).unwrap();
        }
        candidate.mutation_id = format!("human-{dataset}-update");
        candidate.mutation.action = "update".into();
        candidate.mutation.record_id = Some(target.clone());
        candidate.mutation.expected_modified_at_unix_ms = created.revision;
        let updated = store.save_business_with_reauth(&candidate, &signed(host, &candidate)).unwrap().receipt;
        candidate.mutation_id = format!("human-{dataset}-{terminal}");
        candidate.mutation.action = terminal.into();
        candidate.mutation.payload = None;
        candidate.mutation.expected_modified_at_unix_ms = updated.revision;
        let authorization = signed(host, &candidate);
        let removed = store.save_business_with_reauth(&candidate, &authorization).unwrap().receipt;
        assert_eq!(removed.disposition, if terminal == "retire" {"retired"} else {"deleted"});
        assert_eq!(store.save_business_with_reauth(&candidate, &authorization).unwrap().receipt, removed);
        let audit: Value = inspect.query_one("SELECT before_row_json FROM yichen_xingshi.business_mutation_receipts
            WHERE workspace_id=$1 AND mutation_id=$2", &[&WORKSPACE, &candidate.mutation_id]).unwrap().get(0);
        assert_eq!(audit[id_column], target);
        let mut stale = candidate.clone();
        stale.mutation_id = format!("human-{dataset}-stale-delete");
        assert!(store.save_business_with_reauth(&stale, &authorization).is_err(),
            "a candidate-bound receipt never authorizes another mutation ID");
    }
    for dataset in ["formal_memory", "formal_memory_dialogue", "relationship_account_bindings",
        "relationship_person_edges", "cognition_fast_map", "governance_votes"] {
        let mut forbidden = template.clone();
        forbidden.mutation.dataset = dataset.into();
        assert!(formal_business_save_candidate_sha256(&forbidden).is_err(),
            "protected business save cannot bypass the dataset's real owner");
    }
}
