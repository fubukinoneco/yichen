//! Isolated, opt-in governance acceptance test.
//!
//! This intentionally uses the production PostgreSQL store and the production
//! credential host.  It never opens a production database or adds a test-only
//! governance endpoint: `YICHEN_POSTGRES_RUNTIME` must point at the prepared
//! local PostgreSQL runtime and every run creates its own temporary cluster.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use postgres::Client;
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_identity::{
    GovernanceCredentialError, GovernanceCredentialErrorKind, GovernanceCredentialHost,
    GovernanceVoteDecision as CredentialVoteDecision, ProtectedSecretRef, ProtectedSecretStore,
    ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, ReauthPurpose, ReauthReceiptRequest,
    SecretBytes, SecretInput,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BindNativePrincipalRequest, BootstrapInstallationRootRequest,
    CreateGovernanceProposalRequest, EnrollPendingExternalCoreRequest, ExternalCoreAdminStatus,
    GovernanceCredentialState, GovernanceProposalKind, GovernanceProposalRecord,
    GovernanceProposalState, GovernanceReauthPurpose, GovernanceVoteDecision, GovernanceVoteRule,
    PostgresGovernanceStore, PostgresXingshiFormalStore, RecordGovernanceApplyReceiptRequest,
    RuntimeIdentityResolveRequest, RuntimeReadRequest, RuntimeRelationshipHit, USER_GROUP_ID,
    VerifiedExternalVoteReceipt, XingshiFormalErrorKind, YICHEN_NATIVE_INGRESS_DOMAIN,
    beichen_governance_migration_set, runtime_identity_account_key, xingshi_formal_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

const WORKSPACE_ID: &str = "workspace-governance-force";
const ROOT_PERSON_ID: &str = "PID_A";
const SECOND_PERSON_ID: &str = "PID_B";
const THIRD_PERSON_ID: &str = "PID_C";
const FOURTH_PERSON_ID: &str = "PID_D";
const ROOT_NATIVE_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND_NATIVE_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const THIRD_NATIVE_ID: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FOURTH_NATIVE_ID: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

struct MemorySecretStore {
    values: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemorySecretStore {
    fn new() -> Self {
        Self {
            values: Mutex::new(BTreeMap::new()),
        }
    }
}

impl ProtectedSecretStore for MemorySecretStore {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.values.lock().expect("memory secret store lock");
        if values.contains_key(reference.as_str()) {
            return Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::AlreadyExists,
            ));
        }
        values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }

    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError> {
        let values = self.values.lock().expect("memory secret store lock");
        let value = values.get(reference.as_str()).ok_or_else(|| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
        })?;
        SecretBytes::from_bytes(value.clone()).map_err(|_| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
        })
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.values.lock().expect("memory secret store lock");
        if values.remove(reference.as_str()).is_none() {
            return Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ));
        }
        Ok(())
    }
}

struct Candidate {
    reference: String,
    sha256: String,
    byte_length: u64,
}

fn password(value: &str) -> SecretInput {
    SecretInput::from_utf8(value.to_owned()).expect("test password")
}

fn persistence_error() -> GovernanceCredentialError {
    GovernanceCredentialError::new(GovernanceCredentialErrorKind::SecretUnavailable)
}

fn current_time_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_millis(),
    )
    .expect("milliseconds")
}

fn write_candidate(root: &Path, name: &str, body: &[u8]) -> Candidate {
    let path = root.join("candidates").join(name);
    fs::create_dir_all(path.parent().expect("candidate parent")).expect("candidate parent");
    fs::write(&path, body).expect("write candidate");
    Candidate {
        reference: path.to_string_lossy().into_owned(),
        sha256: format!("{:x}", Sha256::digest(body)),
        byte_length: u64::try_from(body.len()).expect("candidate length"),
    }
}

fn create_proposal(
    governance: &PostgresGovernanceStore,
    kind: GovernanceProposalKind,
    candidate: &Candidate,
    target_person_id: Option<&str>,
    target_identity_person_id: Option<&str>,
    desired_beichen_core_enabled: Option<bool>,
    removal_destination_group_id: Option<&str>,
) -> GovernanceProposalRecord {
    governance
        .create_governance_proposal(&CreateGovernanceProposalRequest {
            kind,
            reason: "acceptance fixture".to_owned(),
            candidate_ref: candidate.reference.clone(),
            candidate_sha256: candidate.sha256.clone(),
            candidate_byte_length: candidate.byte_length,
            base_revision: format!("force-base-{}", candidate.sha256),
            target_person_id: target_person_id.map(str::to_owned),
            target_identity_person_id: target_identity_person_id.map(str::to_owned),
            desired_beichen_core_enabled,
            removal_destination_group_id: removal_destination_group_id.map(str::to_owned),
            requested_by_person_id: Some(ROOT_PERSON_ID.to_owned()),
        })
        .expect("create governance proposal")
}

fn receipt(
    host: &GovernanceCredentialHost,
    person_id: &str,
    passphrase: &str,
    proposal: &GovernanceProposalRecord,
    purpose: ReauthPurpose,
    decision: CredentialVoteDecision,
) -> VerifiedExternalVoteReceipt {
    let issued_at_unix_ms = current_time_ms();
    let raw = host
        .verify_and_issue(
            &password(passphrase),
            &ReauthReceiptRequest::new(
                person_id,
                &proposal.proposal_id,
                &proposal.candidate_sha256,
                purpose,
                decision,
                issued_at_unix_ms,
            )
            .expect("receipt request"),
        )
        .expect("issue signed credential receipt");
    raw.verify(&host.public_signing_key(), issued_at_unix_ms)
        .expect("verify signed credential receipt");
    VerifiedExternalVoteReceipt {
        receipt_id: raw.receipt_id().to_owned(),
        person_id: raw.voter_person_id().to_owned(),
        proposal_id: raw.proposal_id().to_owned(),
        candidate_sha256: raw.proposal_hash().to_owned(),
        purpose: match raw.purpose() {
            ReauthPurpose::Vote => GovernanceReauthPurpose::Vote,
            ReauthPurpose::OverrideContentAdopt => GovernanceReauthPurpose::OverrideContentAdopt,
            ReauthPurpose::MigrationMemoryReplace => {
                panic!("migration memory replacement receipt is not a governance vote")
            }
            ReauthPurpose::MemoryPrivilegedMaintain
            | ReauthPurpose::BusinessPrivilegedSave
            | ReauthPurpose::NotebookPrivilegedSave
            | ReauthPurpose::WorkModePrivilegedSwitch => {
                panic!("memory maintenance receipt is not a governance vote")
            }
        },
        decision: match raw.decision() {
            CredentialVoteDecision::Yes => GovernanceVoteDecision::Yes,
            CredentialVoteDecision::No => GovernanceVoteDecision::No,
        },
        credential_revision: raw.credential_revision(),
        issued_at_unix_ms: raw.issued_at_unix_ms(),
        expires_at_unix_ms: raw.expires_at_unix_ms(),
    }
}

fn cast_yes(
    governance: &PostgresGovernanceStore,
    host: &GovernanceCredentialHost,
    person_id: &str,
    passphrase: &str,
    proposal: &GovernanceProposalRecord,
) -> GovernanceProposalRecord {
    governance
        .cast_external_vote(&receipt(
            host,
            person_id,
            passphrase,
            proposal,
            ReauthPurpose::Vote,
            CredentialVoteDecision::Yes,
        ))
        .expect("cast yes vote")
}

fn cast_no(
    governance: &PostgresGovernanceStore,
    host: &GovernanceCredentialHost,
    person_id: &str,
    passphrase: &str,
    proposal: &GovernanceProposalRecord,
) -> GovernanceProposalRecord {
    governance
        .cast_external_vote(&receipt(
            host,
            person_id,
            passphrase,
            proposal,
            ReauthPurpose::Vote,
            CredentialVoteDecision::No,
        ))
        .expect("cast no vote")
}

fn assert_voters(proposal: &GovernanceProposalRecord, expected: &[(&str, &str)]) {
    let actual = proposal
        .voters
        .iter()
        .map(|voter| (voter.principal_kind.as_str(), voter.principal_id.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

fn seed_active_person(
    inspect: &mut Client,
    person_id: &str,
    permission_group_id: &str,
    ordinal: u64,
) {
    let created_at = i64::try_from(10_000 + ordinal).expect("created timestamp");
    let bootstrap_ref = format!("{ordinal:064x}");
    let account_key = format!("test:{person_id}");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_person_identity_registry
             (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
             VALUES ($1, $2, 'current', 'active', $3)",
            &[&WORKSPACE_ID, &person_id, &created_at],
        )
        .expect("seed person identity registry");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records (
                workspace_id, record_id, person_id, occurred_week, source_refs_json,
                origin_run_id, origin_step_id, origin_item_index, revision,
                created_at_unix_ms, updated_at_unix_ms,
                objective_identity_attributes_json, channel_identity_index_json,
                objective_relationships_json, subjective_relationships_json,
                subjective_affinity, knowledge_and_experiences_json,
                long_term_summary, temporary_notes, person_relationships_json,
                permission_group_id, creation_provenance_kind, creation_bootstrap_ref
             ) VALUES (
                $1, $2, $2, 'force_test', '[\"force_test\"]'::jsonb,
                NULL, NULL, NULL, 1,
                $3, $3,
                jsonb_build_object('display_name', $2::text),
                jsonb_build_object($6::text, $2::text),
                '[]'::jsonb, '[]'::jsonb,
                0, '[]'::jsonb,
                concat($2::text, '是治理强制验收中的已确认参与者。'), NULL, '[]'::jsonb,
                $4, 'system_bootstrap', $5
             )",
            &[
                &WORKSPACE_ID,
                &person_id,
                &created_at,
                &permission_group_id,
                &bootstrap_ref,
                &account_key,
            ],
        )
        .expect("seed active person relationship");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_account_bindings
                (workspace_id,account_key,account_value,record_id,person_id,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,$2,$3,$3,$3,$4,$4)",
            &[&WORKSPACE_ID, &account_key, &person_id, &created_at],
        )
        .expect("seed active person account binding");
}

fn assert_native_resolution(
    formal: &PostgresXingshiFormalStore,
    native_principal_id: &str,
    expected_person_id: &str,
) {
    let resolution = formal
        .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: native_principal_id.to_owned(),
        })
        .expect("resolve native identity")
        .expect("expected native identity binding");
    assert_eq!(resolution.person_id, expected_person_id);
}

fn complete_content_apply(
    governance: &PostgresGovernanceStore,
    proposal: &GovernanceProposalRecord,
) {
    let command = governance
        .prepare_content_apply(&proposal.proposal_id)
        .expect("prepare exact content apply");
    assert_eq!(command.proposal_id, proposal.proposal_id);
    assert_eq!(command.candidate_ref, proposal.candidate_ref);
    assert_eq!(command.candidate_sha256, proposal.candidate_sha256);
    assert_eq!(
        command.candidate_byte_length,
        proposal.candidate_byte_length
    );
    assert_eq!(command.base_revision, proposal.base_revision);
    let applied = governance
        .record_content_apply_receipt(&RecordGovernanceApplyReceiptRequest {
            proposal_id: proposal.proposal_id.clone(),
            candidate_sha256: proposal.candidate_sha256.clone(),
            governance_revision: proposal.governance_revision,
            applied: true,
            owner_receipt_sha256: format!("{:x}", Sha256::digest(command.candidate_ref.as_bytes())),
            failure_code: None,
        })
        .expect("record exact content receipt");
    assert_eq!(applied.state, GovernanceProposalState::Applied);
}

fn assert_applied_receipt(inspect: &mut Client, proposal: &GovernanceProposalRecord) {
    let row = inspect
        .query_one(
            "SELECT candidate_sha256, governance_revision, outcome
             FROM beichen_governance.governance_apply_receipts
             WHERE proposal_id = $1",
            &[&proposal.proposal_id],
        )
        .expect("exact apply receipt");
    assert_eq!(
        row.get::<_, String>("candidate_sha256"),
        proposal.candidate_sha256
    );
    assert_eq!(
        u64::try_from(row.get::<_, i64>("governance_revision")).expect("positive receipt revision"),
        proposal.governance_revision
    );
    assert_eq!(row.get::<_, String>("outcome"), "applied");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn exact_sender_profile_and_cognition_projection() {
    struct TemporaryRoot(PathBuf);
    impl Drop for TemporaryRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove isolated sender acceptance root");
        }
    }

    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PostgreSQL runtime"),
    )
    .canonicalize()
    .expect("runtime path");
    let temp = std::env::temp_dir().canonicalize().expect("system TEMP");
    let root = temp.join(format!(
        "yichen-exact-sender-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("new isolated root, never reuse existing data");
    let root = TemporaryRoot(root.canonicalize().expect("canonical isolated root"));
    assert_eq!(root.0.parent(), Some(temp.as_path()));
    eprintln!("isolated PostgreSQL acceptance root: {}", root.0.display());
    let cluster = root.0.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("8".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("migrations"),
        )
        .expect("install fresh formal schema");
    let formal = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("formal store"));
    let mut inspect = catalog.connect(&target).expect("fixture client");
    seed_active_person(&mut inspect, ROOT_PERSON_ID, USER_GROUP_ID, 1);
    seed_active_person(&mut inspect, SECOND_PERSON_ID, USER_GROUP_ID, 2);

    let request = RuntimeIdentityResolveRequest {
        workspace_id: WORKSPACE_ID.to_owned(),
        ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
        stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
        channel_account_id: ROOT_NATIVE_ID.to_owned(),
    };
    let account_key = runtime_identity_account_key(
        &request.ingress_domain,
        &request.stable_endpoint,
        &request.channel_account_id,
    )
    .expect("exact account key");
    let expected = RuntimeRelationshipHit {
        record_id: ROOT_PERSON_ID.to_owned(),
        person_id: ROOT_PERSON_ID.to_owned(),
        objective_identity_attributes: BTreeMap::from([
            ("display_name".to_owned(), "Exact Sender".to_owned()),
            ("occupation".to_owned(), "engineer".to_owned()),
        ]),
        channel_identity_index: BTreeMap::from([
            (format!("test:{ROOT_PERSON_ID}"), ROOT_PERSON_ID.to_owned()),
            (account_key.clone(), ROOT_NATIVE_ID.to_owned()),
        ]),
        channel_identities: serde_json::from_value(json!({"unclassified": {
            "account_ids": [
                {"account_key": account_key, "account_id": ROOT_NATIVE_ID},
                {"account_key": format!("test:{ROOT_PERSON_ID}"), "account_id": ROOT_PERSON_ID},
            ], "nicknames": [], "attributes": {}
        }}))
        .expect("legacy scoped metadata"),
        objective_relationships: vec!["collaborator".to_owned()],
        subjective_relationships: vec!["trusted".to_owned()],
        subjective_affinity: 73,
        knowledge_and_experiences: vec!["shared acceptance work".to_owned()],
        long_term_summary: "Exact sender, not the person mentioned in message text".to_owned(),
        temporary_notes: Some("current note".to_owned()),
        person_relationships: vec![json!({"person_id": SECOND_PERSON_ID, "relation": "colleague"})],
        permission_group_id: USER_GROUP_ID.to_owned(),
        occurred_week: "2026-W39".to_owned(),
        revision: 7,
    };
    inspect
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
                objective_identity_attributes_json=$3, channel_identity_index_json=$4,
                objective_relationships_json=$5, subjective_relationships_json=$6,
                subjective_affinity=$7, knowledge_and_experiences_json=$8,
                long_term_summary=$9, temporary_notes=$10, person_relationships_json=$11,
                occurred_week=$12, revision=7, updated_at_unix_ms=20000
             WHERE workspace_id=$1 AND person_id=$2",
            &[
                &WORKSPACE_ID,
                &ROOT_PERSON_ID,
                &json!(expected.objective_identity_attributes),
                &json!(expected.channel_identity_index),
                &json!(expected.objective_relationships),
                &json!(expected.subjective_relationships),
                &expected.subjective_affinity,
                &json!(expected.knowledge_and_experiences),
                &expected.long_term_summary,
                &expected.temporary_notes,
                &json!(expected.person_relationships),
                &expected.occurred_week,
            ],
        )
        .expect("seed all distinct profile fields");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_account_bindings
                (workspace_id,account_key,account_value,record_id,person_id,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,$2,$3,$4,$4,20000,20000)",
            &[
                &WORKSPACE_ID,
                &account_key,
                &ROOT_NATIVE_ID,
                &ROOT_PERSON_ID,
            ],
        )
        .expect("seed exact native binding");
    let resolved = formal
        .resolve_runtime_identity(&request)
        .expect("execute exact sender SQL")
        .expect("bound sender");
    assert_eq!(resolved.account_key, account_key);
    assert_eq!(resolved.record_id, expected.record_id);
    assert_eq!(resolved.person_id, expected.person_id);
    assert_eq!(resolved.permission_group_id, expected.permission_group_id);
    assert_eq!(resolved.revision, expected.revision);
    assert_eq!(resolved.person_profile.as_ref(), Some(&expected));

    for unbound in [
        RuntimeIdentityResolveRequest {
            channel_account_id: SECOND_PERSON_ID.to_owned(),
            ..request.clone()
        },
        RuntimeIdentityResolveRequest {
            stable_endpoint: "unbound-endpoint".to_owned(),
            ..request.clone()
        },
        RuntimeIdentityResolveRequest {
            workspace_id: "other-workspace".to_owned(),
            ..request.clone()
        },
    ] {
        assert!(
            formal
                .resolve_runtime_identity(&unbound)
                .expect("unbound SQL")
                .is_none()
        );
    }

    for ordinal in 0..6 {
        let id = format!("cognition-{ordinal}");
        inspect
            .execute(
                "INSERT INTO yichen_xingshi.cognition_records
                    (workspace_id,cognition_id,content,revision,created_at_unix_ms,
                     updated_at_unix_ms,source_refs_json)
                 VALUES($1,$2,'acceptance content',1,1,1,'[\"acceptance\"]'::jsonb)",
                &[&WORKSPACE_ID, &id],
            )
            .expect("seed cognition record");
        inspect
            .execute(
                "INSERT INTO yichen_xingshi.cognition_fast_map
                    (workspace_id,cognition_id,short_summary,tags_json,domain,action_hint,
                     cognition_revision,updated_at_unix_ms)
                 VALUES($1,$2,'acceptance','[\"acceptance\"]'::jsonb,
                        'testing','verify acceptance',1,1)",
                &[&WORKSPACE_ID, &id],
            )
            .expect("seed cognition fast map");
    }
    let read = RuntimeReadRequest {
        workspace_id: WORKSPACE_ID.to_owned(),
        query_text: format!("acceptance {SECOND_PERSON_ID}"),
        actor_id: ROOT_NATIVE_ID.to_owned(),
        source_id: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
        source_instance_id: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
        fast_map_limit: 4,
        relationship_limit: 64,
        max_output_bytes: 40_960,
    };
    for actor in [ROOT_NATIVE_ID, SECOND_PERSON_ID] {
        for limit in [1, 4] {
            let projection = formal
                .read_runtime_projection(&RuntimeReadRequest {
                    actor_id: actor.to_owned(),
                    fast_map_limit: limit,
                    ..read.clone()
                })
                .expect("execute cognition SQL with name in body");
            assert_eq!(projection.fast_map_hits.len(), limit as usize);
            assert!(projection.truncated);
            assert!(projection.relationship_hits.is_empty());
            assert_eq!(projection.fast_map_hits[0].cognition_id, "cognition-0");
        }
    }
    let name_only = formal
        .read_runtime_projection(&RuntimeReadRequest {
            query_text: SECOND_PERSON_ID.to_owned(),
            ..read.clone()
        })
        .expect("body-only person name is not a sender lookup");
    assert!(name_only.fast_map_hits.is_empty());
    assert!(name_only.relationship_hits.is_empty());
    assert!(!name_only.truncated);
    assert_eq!(
        formal
            .read_runtime_projection(&RuntimeReadRequest {
                fast_map_limit: 5,
                ..read
            })
            .expect_err("cognition limit above four is rejected")
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );
    eprintln!(
        "verified exact profile fields, unbound sender isolation, cognition max=4, empty relationship hits"
    );
    drop(inspect);
    drop(formal);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
    drop(manager);
    drop(root);
    eprintln!("isolated PostgreSQL acceptance root removed");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn governance_force_acceptance_exercises_fixed_rules_credentials_and_enrollment_binding() {
    run_governance_force_acceptance(GovernanceAcceptanceScope::All);
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn reflection_governance_reuses_one_frozen_proposal_without_applying_pending_content() {
    run_governance_force_acceptance(GovernanceAcceptanceScope::Reflection);
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn governance_apply_receipt_failure_codes_migrate_and_round_trip_safely() {
    run_governance_force_acceptance(GovernanceAcceptanceScope::ApplyReceipts);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GovernanceAcceptanceScope {
    All,
    Reflection,
    ApplyReceipts,
    ToolApproval,
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn tool_approval_setting_is_persistent_independent_and_root_protected() {
    run_governance_force_acceptance(GovernanceAcceptanceScope::ToolApproval);
}

fn run_governance_force_acceptance(scope: GovernanceAcceptanceScope) {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("YICHEN_POSTGRES_RUNTIME is required for this opt-in acceptance test"),
    )
    .canonicalize()
    .expect("PostgreSQL runtime path");
    let root = std::env::temp_dir().join(format!(
        "yichen-governance-force-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("temporary acceptance root");
    let root = root
        .canonicalize()
        .expect("canonical temporary acceptance root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("f".repeat(64)).expect("cluster credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("cluster initializer")
        .initialize(&credential)
        .expect("initialize isolated cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, &cluster, credential).expect("cluster manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("database catalog");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("workspace database key");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .ensure_workspace_database(&key)
        .expect("workspace database");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migration set"),
        )
        .expect("apply formal migrations");
    let governance_migrations = beichen_governance_migration_set().expect("governance migrations");
    let initial_governance_migrations = if scope == GovernanceAcceptanceScope::ApplyReceipts {
        MigrationSet::new(
            governance_migrations.module().clone(),
            vec![governance_migrations.migrations()[0].clone()],
        )
        .expect("original v1 migration")
    } else {
        governance_migrations.clone()
    };
    catalog
        .apply_migrations(&target, &initial_governance_migrations)
        .expect("apply governance migrations");

    let governance = PostgresGovernanceStore::new(catalog.connect(&target).expect("governance"));
    let formal = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("formal"));
    let mut inspect = catalog.connect(&target).expect("inspection client");
    let host = GovernanceCredentialHost::load_or_create(Arc::new(MemorySecretStore::new()), [])
        .expect("in-memory credential host");

    host.register_persisted(ROOT_PERSON_ID, &password("root password"), |_, next| {
        governance
            .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                yichen_identity_id: ROOT_NATIVE_ID.to_owned(),
                workspace_id: WORKSPACE_ID.to_owned(),
                person_id: ROOT_PERSON_ID.to_owned(),
                account_name: "force-root".to_owned(),
                display_name: "Force Root".to_owned(),
                credential_record_id: next.credential_id().to_owned(),
                credential_revision: next.credential_revision(),
                expected_governance_revision: 1,
            })
            .map(|_| ())
            .map_err(|_| persistence_error())
    })
    .expect("bootstrap root credential and root governance identity");
    assert_native_resolution(&formal, ROOT_NATIVE_ID, ROOT_PERSON_ID);

    if scope == GovernanceAcceptanceScope::ToolApproval {
        assert!(!governance.tool_auto_approve().expect("default off"));
        assert!(
            governance
                .set_tool_auto_approve_override(SECOND_PERSON_ID, true, "not root")
                .is_err()
        );
        assert!(
            !governance
                .tool_auto_approve()
                .expect("denial preserves off")
        );
        governance
            .set_tool_auto_approve_override(ROOT_PERSON_ID, true, "enable tools")
            .expect("enable");
        assert!(governance.tool_auto_approve().expect("on"));
        let core: bool = inspect.query_one(
            "SELECT beichen_core_enabled FROM beichen_governance.governance_state WHERE singleton", &[],
        ).expect("core state").get(0);
        assert!(!core, "tool approval must not enable core qualification");
        governance
            .set_beichen_core_enabled_override(ROOT_PERSON_ID, true, "enable core")
            .expect("core switch");
        assert!(
            governance
                .tool_auto_approve()
                .expect("core change preserves tools")
        );
        let reopened =
            PostgresGovernanceStore::new(catalog.connect(&target).expect("reopen settings"));
        assert!(reopened.tool_auto_approve().expect("persisted on"));
        reopened
            .set_tool_auto_approve_override(ROOT_PERSON_ID, false, "disable tools")
            .expect("disable");
        assert!(!governance.tool_auto_approve().expect("live off"));
        let core: bool = inspect.query_one(
            "SELECT beichen_core_enabled FROM beichen_governance.governance_state WHERE singleton", &[],
        ).expect("core remains enabled").get(0);
        assert!(core);
        let audit: i64 = inspect.query_one(
            "SELECT count(*) FROM beichen_governance.governance_override_events WHERE action_kind='set_tool_auto_approve'", &[],
        ).expect("tool approval audit").get(0);
        assert_eq!(audit, 2);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated tool approval cluster");
        return;
    }

    if scope == GovernanceAcceptanceScope::ApplyReceipts {
        let prepare = |name: &str| {
            let candidate = write_candidate(&root, name, name.as_bytes());
            let proposal = create_proposal(
                &governance,
                GovernanceProposalKind::PersonaUpdate,
                &candidate,
                None,
                None,
                None,
                None,
            );
            let approved = cast_yes(
                &governance,
                &host,
                ROOT_PERSON_ID,
                "root password",
                &proposal,
            );
            assert_eq!(approved.state, GovernanceProposalState::Approved);
            governance
                .prepare_content_apply(&approved.proposal_id)
                .expect("begin owner apply");
            RecordGovernanceApplyReceiptRequest {
                proposal_id: approved.proposal_id,
                candidate_sha256: approved.candidate_sha256,
                governance_revision: approved.governance_revision,
                applied: false,
                owner_receipt_sha256: format!("{:x}", Sha256::digest(name.as_bytes())),
                failure_code: None,
            }
        };
        let legacy = prepare("legacy-receipt.json");
        inspect
            .execute(
                "INSERT INTO beichen_governance.governance_apply_receipts
             (proposal_id, receipt_id, candidate_sha256, governance_revision,
              outcome, owner_receipt_sha256, recorded_at)
             VALUES ($1, 'legacy-receipt', $2, $3, 'failed', $4, now())",
                &[
                    &legacy.proposal_id,
                    &legacy.candidate_sha256,
                    &(legacy.governance_revision as i64),
                    &legacy.owner_receipt_sha256,
                ],
            )
            .expect("old v1 receipt without failure field");
        inspect
            .execute(
                "UPDATE beichen_governance.governance_proposals SET state = 'apply_failed'
             WHERE proposal_id = $1",
                &[&legacy.proposal_id],
            )
            .expect("old failed terminal state");
        catalog
            .apply_migrations(&target, &governance_migrations)
            .expect("upgrade existing v1 to v2");
        let old = governance
            .content_apply_receipt(&legacy.proposal_id)
            .expect("read legacy")
            .expect("old receipt");
        assert!(!old.applied);
        assert_eq!(old.failure_code, None);
        assert_eq!(old.owner_receipt_sha256, legacy.owner_receipt_sha256);
        governance
            .record_content_apply_receipt(&legacy)
            .expect("legacy replay remains idempotent");
        let mut replay = legacy.clone();
        replay.failure_code = Some("beichen.governance.content_apply_failed".to_owned());
        governance
            .record_content_apply_receipt(&replay)
            .expect("same owner receipt stays idempotent after upgrade");
        assert_eq!(
            governance
                .content_apply_receipt(&legacy.proposal_id)
                .expect("read legacy replay")
                .expect("legacy receipt")
                .failure_code,
            None
        );
        replay.owner_receipt_sha256 = "d".repeat(64);
        assert_eq!(
            governance
                .record_content_apply_receipt(&replay)
                .expect_err("legacy replay still fences owner hash")
                .kind(),
            XingshiFormalErrorKind::Conflict
        );

        let mut failed = prepare("known-failure.json");
        assert!(
            governance
                .content_apply_receipt(&failed.proposal_id)
                .expect("no receipt yet")
                .is_none()
        );
        failed.failure_code = Some("beichen.governance.persona.base_revision_mismatch".to_owned());
        let mut invalid = failed.clone();
        invalid.failure_code = Some("private-path-password-exception".to_owned());
        assert_eq!(
            governance
                .record_content_apply_receipt(&invalid)
                .expect_err("unsafe code rejected")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
        invalid = failed.clone();
        invalid.applied = true;
        assert_eq!(
            governance
                .record_content_apply_receipt(&invalid)
                .expect_err("successful failure rejected")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
        let result = governance
            .record_content_apply_receipt(&failed)
            .expect("persist safe failed receipt");
        assert_eq!(result.state, GovernanceProposalState::ApplyFailed);
        governance
            .record_content_apply_receipt(&failed)
            .expect("identical retry");
        let record = governance
            .content_apply_receipt(&failed.proposal_id)
            .expect("read known failure")
            .expect("failure receipt");
        assert_eq!(record.failure_code, failed.failure_code);
        assert!(!record.applied);
        let mut changed = failed.clone();
        changed.failure_code = Some("beichen.governance.content_apply_failed".to_owned());
        assert_eq!(
            governance
                .record_content_apply_receipt(&changed)
                .expect_err("reason bound to immutable receipt")
                .kind(),
            XingshiFormalErrorKind::Conflict
        );
        assert!(inspect.execute(
            "UPDATE beichen_governance.governance_apply_receipts SET failure_code = 'private exception'
             WHERE proposal_id = $1", &[&failed.proposal_id],
        ).is_err());
        assert!(
            inspect
                .execute(
                    "UPDATE beichen_governance.governance_apply_receipts SET outcome = 'applied'
             WHERE proposal_id = $1",
                    &[&failed.proposal_id],
                )
                .is_err()
        );

        let mut success = prepare("success-receipt.json");
        success.applied = true;
        governance
            .record_content_apply_receipt(&success)
            .expect("success without failure code");
        let success = governance
            .content_apply_receipt(&success.proposal_id)
            .expect("read success")
            .expect("success receipt");
        assert!(success.applied);
        assert_eq!(success.failure_code, None);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated receipt cluster");
        return;
    }

    for (ordinal, kind) in [
        GovernanceProposalKind::PersonaUpdate,
        GovernanceProposalKind::WorkModeUpdate,
    ]
    .into_iter()
    .enumerate()
    {
        let request = CreateGovernanceProposalRequest {
            kind,
            reason: "Reflection candidate ready for review".to_owned(),
            candidate_ref: format!("governance/candidates/reflection-{ordinal}.json"),
            candidate_sha256: "a".repeat(64),
            candidate_byte_length: 32,
            base_revision: "unchanged-prompt-base".to_owned(),
            target_person_id: None,
            target_identity_person_id: None,
            desired_beichen_core_enabled: None,
            removal_destination_group_id: None,
            requested_by_person_id: None,
        };
        let nrg = format!("NRG_{ordinal:040x}");
        let document_sha = "b".repeat(64);
        let first = governance
            .create_reflection_governance_proposal(&request, &nrg, &document_sha)
            .expect("reflection proposal is permitted while software core authority is disabled");
        let resumed = governance
            .create_reflection_governance_proposal(&request, &nrg, &document_sha)
            .expect("same outbox and frozen candidate replay");
        assert_eq!(first.proposal_id, resumed.proposal_id);
        assert_eq!(first.deadline_at_unix_ms, resumed.deadline_at_unix_ms);
        assert_eq!(first.state, GovernanceProposalState::Pending);
        assert_eq!(first.vote_rule, GovernanceVoteRule::StrictTwoThirds);
        assert!(
            governance
                .prepare_content_apply(&first.proposal_id)
                .is_err()
        );
        let ordinary = governance
            .create_governance_proposal(&request)
            .expect("ordinary proposal");
        assert_ne!(ordinary.proposal_id, first.proposal_id);
        let conflict = CreateGovernanceProposalRequest {
            candidate_sha256: "c".repeat(64),
            ..request
        };
        assert!(
            governance
                .create_reflection_governance_proposal(&conflict, &nrg, &document_sha)
                .is_err()
        );
    }

    if scope == GovernanceAcceptanceScope::Reflection {
        manager
            .stop(yichen_runtime::StopReason::ApplicationShutdown)
            .expect("stop isolated reflection cluster");
        return;
    }

    seed_active_person(&mut inspect, SECOND_PERSON_ID, USER_GROUP_ID, 2);
    seed_active_person(&mut inspect, THIRD_PERSON_ID, USER_GROUP_ID, 3);
    seed_active_person(&mut inspect, FOURTH_PERSON_ID, USER_GROUP_ID, 4);

    // An existing administrator cannot bind another person's native identity by
    // calling the ordinary self-binding API.
    let second_account_key = runtime_identity_account_key(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        SECOND_NATIVE_ID,
    )
    .expect("second account key");
    assert_eq!(
        governance
            .bind_native_principal(&BindNativePrincipalRequest {
                actor_person_id: ROOT_PERSON_ID.to_owned(),
                workspace_id: WORKSPACE_ID.to_owned(),
                target_person_id: SECOND_PERSON_ID.to_owned(),
                native_principal_id: SECOND_NATIVE_ID.to_owned(),
                expected_relationship_revision: 1,
                expected_governance_revision: 2,
            })
            .expect_err("existing core cannot bind another person")
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );
    assert!(
        formal
            .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
                workspace_id: WORKSPACE_ID.to_owned(),
                ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
                stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
                channel_account_id: SECOND_NATIVE_ID.to_owned(),
            })
            .expect("unbound target resolution")
            .is_none()
    );

    let add_second = create_proposal(
        &governance,
        GovernanceProposalKind::AddExternalCoreAdmin,
        &write_candidate(&root, "add-second.json", br#"{"person":"second"}"#),
        Some(SECOND_PERSON_ID),
        Some(SECOND_NATIVE_ID),
        None,
        None,
    );
    assert_eq!(add_second.vote_rule, GovernanceVoteRule::Unanimous);
    assert_eq!(add_second.required_approvals, Some(1));
    assert_voters(&add_second, &[("person", ROOT_PERSON_ID)]);
    assert_eq!(
        governance
            .enroll_pending_external_core_for_proposal(&EnrollPendingExternalCoreRequest {
                yichen_identity_id: THIRD_NATIVE_ID.to_owned(),
                proposal_id: add_second.proposal_id.clone(),
                person_id: SECOND_PERSON_ID.to_owned(),
                credential_record_id: "gcred11111111111111111111111111111111".to_owned(),
                credential_revision: 1,
            })
            .expect_err("proposal cannot bind an identity other than its frozen target")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    host.register_persisted(SECOND_PERSON_ID, &password("second password"), |_, next| {
        governance
            .enroll_pending_external_core_for_proposal(&EnrollPendingExternalCoreRequest {
                yichen_identity_id: SECOND_NATIVE_ID.to_owned(),
                proposal_id: add_second.proposal_id.clone(),
                person_id: SECOND_PERSON_ID.to_owned(),
                credential_record_id: next.credential_id().to_owned(),
                credential_revision: next.credential_revision(),
            })
            .map(|_| ())
            .map_err(|_| persistence_error())
    })
    .expect("enroll second core candidate");
    assert_native_resolution(&formal, SECOND_NATIVE_ID, SECOND_PERSON_ID);
    let enrollment_binding = inspect
        .query_one(
            "SELECT account_value, record_id, person_id
             FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id = $1 AND account_key = $2",
            &[&WORKSPACE_ID, &second_account_key],
        )
        .expect("frozen enrollment native identity binding");
    assert_eq!(
        enrollment_binding.get::<_, String>("account_value"),
        SECOND_NATIVE_ID
    );
    assert_eq!(
        enrollment_binding.get::<_, String>("record_id"),
        SECOND_PERSON_ID
    );
    assert_eq!(
        enrollment_binding.get::<_, String>("person_id"),
        SECOND_PERSON_ID
    );
    let pending_second = governance
        .get_external_core_admin(SECOND_PERSON_ID)
        .expect("read pending second core")
        .expect("pending second core");
    assert_eq!(pending_second.status, ExternalCoreAdminStatus::Pending);
    assert!(!pending_second.may_cast_vote());
    assert_eq!(
        governance
            .cast_external_vote(&receipt(
                &host,
                SECOND_PERSON_ID,
                "second password",
                &add_second,
                ReauthPurpose::Vote,
                CredentialVoteDecision::Yes,
            ))
            .expect_err("pending candidate cannot vote before approval")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            ROOT_PERSON_ID,
            "root password",
            &add_second
        )
        .state,
        GovernanceProposalState::Approved
    );
    assert_eq!(
        governance
            .apply_approved_governance_change(&add_second.proposal_id)
            .expect("apply second core admission")
            .state,
        GovernanceProposalState::Applied
    );
    assert_applied_receipt(&mut inspect, &add_second);
    assert_eq!(
        governance
            .get_external_core_admin(SECOND_PERSON_ID)
            .expect("read approved second core")
            .expect("second core")
            .status,
        ExternalCoreAdminStatus::Active
    );

    let add_third = create_proposal(
        &governance,
        GovernanceProposalKind::AddExternalCoreAdmin,
        &write_candidate(&root, "add-third.json", br#"{"person":"third"}"#),
        Some(THIRD_PERSON_ID),
        Some(THIRD_NATIVE_ID),
        None,
        None,
    );
    assert_eq!(add_third.required_approvals, Some(2));
    assert_voters(
        &add_third,
        &[("person", ROOT_PERSON_ID), ("person", SECOND_PERSON_ID)],
    );
    host.register_persisted(THIRD_PERSON_ID, &password("third password"), |_, next| {
        governance
            .enroll_pending_external_core_for_proposal(&EnrollPendingExternalCoreRequest {
                yichen_identity_id: THIRD_NATIVE_ID.to_owned(),
                proposal_id: add_third.proposal_id.clone(),
                person_id: THIRD_PERSON_ID.to_owned(),
                credential_record_id: next.credential_id().to_owned(),
                credential_revision: next.credential_revision(),
            })
            .map(|_| ())
            .map_err(|_| persistence_error())
    })
    .expect("enroll third core candidate");
    assert_native_resolution(&formal, THIRD_NATIVE_ID, THIRD_PERSON_ID);
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            ROOT_PERSON_ID,
            "root password",
            &add_third
        )
        .state,
        GovernanceProposalState::Pending
    );
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            SECOND_PERSON_ID,
            "second password",
            &add_third
        )
        .state,
        GovernanceProposalState::Approved
    );
    governance
        .apply_approved_governance_change(&add_third.proposal_id)
        .expect("apply third core admission");
    assert_applied_receipt(&mut inspect, &add_third);

    let switch_on = create_proposal(
        &governance,
        GovernanceProposalKind::BeichenCoreSwitch,
        &write_candidate(&root, "beichen-on.json", br#"{"enabled":true}"#),
        None,
        None,
        Some(true),
        None,
    );
    assert_eq!(switch_on.vote_rule, GovernanceVoteRule::Unanimous);
    assert_eq!(switch_on.required_approvals, Some(3));
    assert_voters(
        &switch_on,
        &[
            ("person", ROOT_PERSON_ID),
            ("person", SECOND_PERSON_ID),
            ("person", THIRD_PERSON_ID),
        ],
    );
    cast_yes(
        &governance,
        &host,
        ROOT_PERSON_ID,
        "root password",
        &switch_on,
    );
    cast_yes(
        &governance,
        &host,
        SECOND_PERSON_ID,
        "second password",
        &switch_on,
    );
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            THIRD_PERSON_ID,
            "third password",
            &switch_on
        )
        .state,
        GovernanceProposalState::Approved
    );
    governance
        .apply_approved_governance_change(&switch_on.proposal_id)
        .expect("enable Beichen core voter");
    assert_applied_receipt(&mut inspect, &switch_on);

    let persona = create_proposal(
        &governance,
        GovernanceProposalKind::PersonaUpdate,
        &write_candidate(&root, "persona.json", br#"{"persona":"force"}"#),
        None,
        None,
        None,
        None,
    );
    assert_eq!(persona.vote_rule, GovernanceVoteRule::StrictTwoThirds);
    assert_eq!(persona.required_approvals, Some(3));
    assert_voters(
        &persona,
        &[
            ("person", ROOT_PERSON_ID),
            ("person", SECOND_PERSON_ID),
            ("person", THIRD_PERSON_ID),
            ("software", "beichen"),
        ],
    );
    cast_yes(
        &governance,
        &host,
        ROOT_PERSON_ID,
        "root password",
        &persona,
    );
    cast_yes(
        &governance,
        &host,
        SECOND_PERSON_ID,
        "second password",
        &persona,
    );
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            THIRD_PERSON_ID,
            "third password",
            &persona
        )
        .state,
        GovernanceProposalState::Approved,
        "strict two-thirds accepts three of four snapshot voters"
    );
    complete_content_apply(&governance, &persona);
    assert_applied_receipt(&mut inspect, &persona);

    let work_mode = create_proposal(
        &governance,
        GovernanceProposalKind::WorkModeUpdate,
        &write_candidate(&root, "work-mode.json", br#"{"mode":"focus"}"#),
        None,
        None,
        None,
        None,
    );
    assert_eq!(work_mode.vote_rule, GovernanceVoteRule::StrictTwoThirds);
    assert_eq!(work_mode.required_approvals, Some(3));
    assert_voters(
        &work_mode,
        &[
            ("person", ROOT_PERSON_ID),
            ("person", SECOND_PERSON_ID),
            ("person", THIRD_PERSON_ID),
            ("software", "beichen"),
        ],
    );
    assert_eq!(
        host.verify_and_issue(
            &password("wrong password"),
            &ReauthReceiptRequest::new(
                ROOT_PERSON_ID,
                &work_mode.proposal_id,
                &work_mode.candidate_sha256,
                ReauthPurpose::OverrideContentAdopt,
                CredentialVoteDecision::Yes,
                current_time_ms(),
            )
            .expect("wrong-password request"),
        )
        .expect_err("wrong password must not yield an override receipt")
        .kind(),
        GovernanceCredentialErrorKind::AuthenticationFailed
    );
    let work_override = governance
        .adopt_content_proposal_with_override(&receipt(
            &host,
            ROOT_PERSON_ID,
            "root password",
            &work_mode,
            ReauthPurpose::OverrideContentAdopt,
            CredentialVoteDecision::Yes,
        ))
        .expect("password override may adopt a work mode proposal");
    assert_eq!(
        work_override.proposal.state,
        GovernanceProposalState::Applying
    );
    governance
        .record_content_apply_receipt(&RecordGovernanceApplyReceiptRequest {
            proposal_id: work_mode.proposal_id.clone(),
            candidate_sha256: work_mode.candidate_sha256.clone(),
            governance_revision: work_mode.governance_revision,
            applied: true,
            owner_receipt_sha256: format!("{:x}", Sha256::digest(b"work-mode-owner")),
            failure_code: None,
        })
        .expect("record password-override work mode receipt");
    assert_applied_receipt(&mut inspect, &work_mode);

    let canvas = create_proposal(
        &governance,
        GovernanceProposalKind::CanvasReplace,
        &write_candidate(&root, "canvas.json", br#"{"canvas":"force"}"#),
        None,
        None,
        None,
        None,
    );
    assert_eq!(canvas.vote_rule, GovernanceVoteRule::AllVotersMajority);
    assert_eq!(canvas.required_approvals, None);
    assert_voters(
        &canvas,
        &[
            ("person", ROOT_PERSON_ID),
            ("person", SECOND_PERSON_ID),
            ("person", THIRD_PERSON_ID),
            ("software", "beichen"),
        ],
    );
    assert_eq!(
        governance
            .adopt_content_proposal_with_override(&receipt(
                &host,
                ROOT_PERSON_ID,
                "root password",
                &canvas,
                ReauthPurpose::OverrideContentAdopt,
                CredentialVoteDecision::Yes,
            ))
            .expect_err("canvas cannot use password override")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    cast_yes(&governance, &host, ROOT_PERSON_ID, "root password", &canvas);
    cast_yes(
        &governance,
        &host,
        SECOND_PERSON_ID,
        "second password",
        &canvas,
    );
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            THIRD_PERSON_ID,
            "third password",
            &canvas
        )
        .state,
        GovernanceProposalState::Pending,
        "canvas waits for every frozen voter"
    );
    let canvas_outcome = governance
        .cast_beichen_vote(&canvas.proposal_id, GovernanceVoteDecision::Yes)
        .expect("Beichen votes on enabled canvas proposal");
    assert_eq!(
        canvas_outcome.proposal.state,
        GovernanceProposalState::Applying
    );
    let canvas_command = canvas_outcome
        .apply_command
        .expect("exact canvas apply command");
    assert_eq!(canvas_command.candidate_sha256, canvas.candidate_sha256);
    governance
        .record_content_apply_receipt(&RecordGovernanceApplyReceiptRequest {
            proposal_id: canvas.proposal_id.clone(),
            candidate_sha256: canvas.candidate_sha256.clone(),
            governance_revision: canvas.governance_revision,
            applied: true,
            owner_receipt_sha256: format!("{:x}", Sha256::digest(b"canvas-owner")),
            failure_code: None,
        })
        .expect("record canvas receipt");
    assert_applied_receipt(&mut inspect, &canvas);

    let switch_off = create_proposal(
        &governance,
        GovernanceProposalKind::BeichenCoreSwitch,
        &write_candidate(&root, "beichen-off.json", br#"{"enabled":false}"#),
        None,
        None,
        Some(false),
        None,
    );
    assert_eq!(
        governance
            .adopt_content_proposal_with_override(&receipt(
                &host,
                ROOT_PERSON_ID,
                "root password",
                &switch_off,
                ReauthPurpose::OverrideContentAdopt,
                CredentialVoteDecision::Yes,
            ))
            .expect_err("core switch cannot use password override")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    assert_eq!(
        cast_no(
            &governance,
            &host,
            ROOT_PERSON_ID,
            "root password",
            &switch_off
        )
        .state,
        GovernanceProposalState::Rejected
    );

    let add_fourth = create_proposal(
        &governance,
        GovernanceProposalKind::AddExternalCoreAdmin,
        &write_candidate(&root, "add-fourth.json", br#"{"person":"fourth"}"#),
        Some(FOURTH_PERSON_ID),
        Some(FOURTH_NATIVE_ID),
        None,
        None,
    );
    assert_eq!(
        governance
            .adopt_content_proposal_with_override(&receipt(
                &host,
                ROOT_PERSON_ID,
                "root password",
                &add_fourth,
                ReauthPurpose::OverrideContentAdopt,
                CredentialVoteDecision::Yes,
            ))
            .expect_err("membership changes cannot use password override")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    assert_eq!(
        cast_no(
            &governance,
            &host,
            ROOT_PERSON_ID,
            "root password",
            &add_fourth
        )
        .state,
        GovernanceProposalState::Rejected
    );

    let remove_third = create_proposal(
        &governance,
        GovernanceProposalKind::RemoveExternalCoreAdmin,
        &write_candidate(&root, "remove-third.json", br#"{"person":"third"}"#),
        Some(THIRD_PERSON_ID),
        None,
        None,
        Some(USER_GROUP_ID),
    );
    assert_eq!(remove_third.vote_rule, GovernanceVoteRule::Unanimous);
    assert_eq!(remove_third.required_approvals, Some(3));
    assert_voters(
        &remove_third,
        &[
            ("person", ROOT_PERSON_ID),
            ("person", SECOND_PERSON_ID),
            ("software", "beichen"),
        ],
    );
    cast_yes(
        &governance,
        &host,
        ROOT_PERSON_ID,
        "root password",
        &remove_third,
    );
    cast_yes(
        &governance,
        &host,
        SECOND_PERSON_ID,
        "second password",
        &remove_third,
    );
    assert_eq!(
        governance
            .cast_beichen_vote(&remove_third.proposal_id, GovernanceVoteDecision::Yes)
            .expect("Beichen votes remove proposal")
            .proposal
            .state,
        GovernanceProposalState::Approved
    );
    governance
        .apply_approved_governance_change(&remove_third.proposal_id)
        .expect("apply core removal");
    assert_applied_receipt(&mut inspect, &remove_third);
    let removed = governance
        .get_external_core_admin(THIRD_PERSON_ID)
        .expect("read removed core")
        .expect("removed core record");
    assert_eq!(removed.status, ExternalCoreAdminStatus::Removed);
    assert_eq!(removed.credential_state, GovernanceCredentialState::Revoked);
    assert_eq!(
        inspect
            .query_one(
                "SELECT permission_group_id FROM yichen_xingshi.relationship_records
                 WHERE workspace_id = $1 AND person_id = $2",
                &[&WORKSPACE_ID, &THIRD_PERSON_ID],
            )
            .expect("removed third relationship")
            .get::<_, String>("permission_group_id"),
        USER_GROUP_ID
    );

    let expiring = create_proposal(
        &governance,
        GovernanceProposalKind::BeichenCoreSwitch,
        &write_candidate(
            &root,
            "expired-beichen-switch.json",
            br#"{"enabled":false,"reason":"expiry"}"#,
        ),
        None,
        None,
        Some(false),
        None,
    );
    cast_yes(
        &governance,
        &host,
        ROOT_PERSON_ID,
        "root password",
        &expiring,
    );
    assert_eq!(
        cast_yes(
            &governance,
            &host,
            SECOND_PERSON_ID,
            "second password",
            &expiring,
        )
        .state,
        GovernanceProposalState::Approved,
        "the expiry fixture begins from an approved but not yet applied proposal"
    );
    // The production schema makes binding fields immutable.  Only this
    // isolated test fixture temporarily ages an otherwise valid proposal so
    // the production lazy-reconciliation path can be exercised without a
    // second expiry scheduler or a test-only API.
    inspect
        .batch_execute(
            "ALTER TABLE beichen_governance.governance_proposals
             DISABLE TRIGGER governance_proposal_binding_immutable",
        )
        .expect("disable immutable trigger in isolated fixture");
    inspect
        .execute(
            "UPDATE beichen_governance.governance_proposals
             SET created_at = now() - INTERVAL '169 hours',
                 deadline_at = now() - INTERVAL '1 hour'
             WHERE proposal_id = $1",
            &[&expiring.proposal_id],
        )
        .expect("age isolated proposal");
    inspect
        .batch_execute(
            "ALTER TABLE beichen_governance.governance_proposals
             ENABLE TRIGGER governance_proposal_binding_immutable",
        )
        .expect("restore immutable trigger");
    assert_eq!(
        governance
            .governance_proposal(&expiring.proposal_id)
            .expect("read reconciles expired proposal")
            .state,
        GovernanceProposalState::Expired
    );
    assert_eq!(
        governance
            .cast_external_vote(&receipt(
                &host,
                ROOT_PERSON_ID,
                "root password",
                &expiring,
                ReauthPurpose::Vote,
                CredentialVoteDecision::Yes,
            ))
            .expect_err("expired proposal cannot accept a vote")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    assert_eq!(
        governance
            .apply_approved_governance_change(&expiring.proposal_id)
            .expect_err("expired proposal cannot execute")
            .kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
}
