//! Opt-in regression: business writes, bootstrap updates, and content boundaries.
//! Only the PostgreSQL binaries are reused; all data lives in a fresh temp cluster.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use postgres::{Client, error::SqlState};
use serde_json::{Value, json};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BootstrapInstallationRootRequest, BusinessMutationReceipt, BusinessMutationRequest,
    PostgresGovernanceStore, PostgresXingshiFormalStore, RuntimeBusinessGetRequest,
    RuntimeReadRequest, XingshiFormalErrorKind, beichen_governance_migration_set,
    xingshi_formal_migration_set,
};

const WORKSPACE: &str = "workspace-business-write-audit-20260929";
const PERSON: &str = "PID_WRITE_AUDIT_ROOT";
const SOURCE: &str = "20260827-010203004+0800-000000001A";

struct IsolatedCluster {
    root: PathBuf,
    manager: Option<PostgresProcessManager>,
}

impl Drop for IsolatedCluster {
    fn drop(&mut self) {
        // Never delete a data directory unless shutdown succeeded, including on panic.
        let stopped = self
            .manager
            .as_mut()
            .is_none_or(|manager| manager.stop(StopReason::ApplicationShutdown).is_ok());
        self.manager.take();
        let cleaned = stopped && fs::remove_dir_all(&self.root).is_ok();
        if !cleaned {
            eprintln!(
                "isolated audit cleanup failed; retained {}",
                self.root.display()
            );
            if !std::thread::panicking() {
                panic!("isolated audit shutdown/cleanup failed");
            }
        }
    }
}

fn request(
    dataset: &str,
    action: &str,
    previous: Option<&BusinessMutationReceipt>,
    payload: Option<Value>,
) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: dataset.into(),
        action: action.into(),
        record_id: previous.map(|receipt| receipt.record_id.clone()),
        person_id: None,
        expected_revision: previous.and_then(|receipt| receipt.revision),
        expected_modified_at_unix_ms: None,
        payload,
        reason: "isolated write audit 20260929".into(),
        source_refs: vec![SOURCE.into()],
    }
}

fn commit(
    store: &PostgresXingshiFormalStore,
    id: &str,
    request: &BusinessMutationRequest,
    disposition: &str,
) -> BusinessMutationReceipt {
    let receipt = store.mutate_business(WORKSPACE, id, request).expect(id);
    assert_eq!(receipt.dataset, request.dataset);
    assert_eq!(receipt.action, request.action);
    assert_eq!(receipt.disposition, disposition);
    assert_eq!(receipt.mutation_id, id);
    assert_eq!(
        store
            .mutate_business(WORKSPACE, id, request)
            .expect("idempotent receipt replay"),
        receipt
    );
    if let Some(revision) = receipt.revision {
        if let Some(previous) = request.expected_revision {
            assert!(revision > previous, "CAS token must advance");
        }
        store
            .get_business_chunk(&RuntimeBusinessGetRequest {
                workspace_id: WORKSPACE.into(),
                dataset: request.dataset.clone(),
                record_id: receipt.record_id.clone(),
                revision,
                byte_offset: 0,
                max_output_bytes: 32_768,
            })
            .expect("public business reader sees committed revision");
    } else {
        assert!(matches!(disposition, "deleted" | "retired"));
    }
    receipt
}

fn stale(store: &PostgresXingshiFormalStore, id: &str, mut request: BusinessMutationRequest) {
    request.expected_revision = Some(1);
    assert_eq!(
        store
            .mutate_business(WORKSPACE, id, &request)
            .expect_err("stale CAS must reject")
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
}

fn count(inspect: &mut Client, table: &str, column: &str, id: &str) -> i64 {
    inspect
        .query_one(
            &format!(
                "SELECT count(*) FROM yichen_xingshi.{table} WHERE workspace_id=$1 AND {column}=$2"
            ),
            &[&WORKSPACE, &id],
        )
        .expect("read row presence")
        .get(0)
}

fn assert_source(inspect: &mut Client, table: &str, column: &str, id: &str) {
    let refs: Value = inspect.query_one(&format!("SELECT source_refs_json FROM yichen_xingshi.{table} WHERE workspace_id=$1 AND {column}=$2"), &[&WORKSPACE, &id]).expect("read canonical source refs").get(0);
    assert_eq!(refs, json!([SOURCE]));
}

fn assert_sql_content_limit(inspect: &mut Client, table: &str, column: &str, id: &str) {
    // SQL-only probe: this is not a formal proposal or a model execution.
    // An implicit single-statement transaction isolates the expected CHECK failure.
    let error = inspect
        .execute(
            &format!(
                "UPDATE yichen_xingshi.{table} SET content=$3 WHERE workspace_id=$1 AND {column}=$2"
            ),
            &[&WORKSPACE, &id, &"a".repeat(65_537)],
        )
        .expect_err("schema content limit rejects 65537 ASCII chars");
    assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION));
    let content: String = inspect
        .query_one(
            &format!(
                "SELECT content FROM yichen_xingshi.{table} WHERE workspace_id=$1 AND {column}=$2"
            ),
            &[&WORKSPACE, &id],
        )
        .expect("failed SQL preserved row")
        .get(0);
    assert!(content.len() < 65_537);
}

fn bootstrap_partial_update_preserves_origin(
    store: &PostgresXingshiFormalStore,
    inspect: &mut Client,
) {
    let before: Value = inspect.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND record_id=$2", &[&WORKSPACE, &PERSON]).expect("real bootstrap relationship").get(0);
    assert_eq!(before["occurred_week"], "system_bootstrap");
    assert_eq!(before["creation_provenance_kind"], "system_bootstrap");
    for (name, payload) in [
        ("temporary-notes", json!({"temporary_notes":"audit note"})),
        (
            "qq",
            json!({"objective_identity_attributes":{"qq":"2317025915"}}),
        ),
    ] {
        let current: Value = inspect.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND record_id=$2", &[&WORKSPACE, &PERSON]).expect("current bootstrap row").get(0);
        let mut update = request("relationship_records", "update", None, Some(payload));
        update.person_id = Some(PERSON.into());
        update.expected_modified_at_unix_ms = Some(
            current["revision"].as_u64().expect("revision").max(
                current["updated_at_unix_ms"]
                    .as_u64()
                    .expect("modified time"),
            ),
        );
        commit(
            store,
            &format!("audit-bootstrap-{name}"),
            &update,
            "updated",
        );
    }
    let row: Value = inspect.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND record_id=$2", &[&WORKSPACE, &PERSON]).expect("bootstrap update readback").get(0);
    for value in ["system_bootstrap", "2026-W99"] {
        let mut update = request(
            "relationship_records",
            "update",
            None,
            Some(json!({"occurred_week": value})),
        );
        update.person_id = Some(PERSON.into());
        update.expected_modified_at_unix_ms = Some(
            row["revision"]
                .as_u64()
                .expect("revision")
                .max(row["updated_at_unix_ms"].as_u64().expect("modified time")),
        );
        let error = store
            .mutate_business(
                WORKSPACE,
                &format!("audit-bootstrap-invalid-{value}"),
                &update,
            )
            .expect_err("supplied week still requires ISO format");
        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
        assert_eq!(error.diagnostic_stage(), Some("payload.occurred_week"));
    }
    let after_invalid: Value = inspect.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND record_id=$2", &[&WORKSPACE, &PERSON]).expect("invalid update rollback").get(0);
    assert_eq!(after_invalid, row);
    let mut stale_update = request(
        "relationship_records",
        "update",
        None,
        Some(json!({"temporary_notes":"stale"})),
    );
    stale_update.person_id = Some(PERSON.into());
    stale_update.expected_modified_at_unix_ms = Some(
        before["revision"]
            .as_u64()
            .expect("original relationship revision")
            .max(
                before["updated_at_unix_ms"]
                    .as_u64()
                    .expect("original relationship update timestamp"),
            ),
    );
    assert_eq!(
        store
            .mutate_business(WORKSPACE, "audit-bootstrap-stale", &stale_update)
            .expect_err("stale relationship mutation rejected")
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert_eq!(row["temporary_notes"], "audit note");
    assert_eq!(
        row["objective_identity_attributes_json"]["qq"],
        "2317025915"
    );
    assert_eq!(row["creation_provenance_kind"], "system_bootstrap");
    assert_eq!(row["occurred_week"], "system_bootstrap");
    for field in [
        "channel_identity_index_json",
        "permission_group_id",
        "source_refs_json",
    ] {
        assert_eq!(row[field], before[field]);
    }
    assert_eq!(
        row["creation_bootstrap_ref"],
        before["creation_bootstrap_ref"]
    );
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated temporary cluster"]
fn isolated_business_write_action_matrix_and_bootstrap_regressions() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("YICHEN_POSTGRES_RUNTIME required"),
    )
    .canonicalize()
    .expect("runtime path");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let temp = std::env::temp_dir()
        .canonicalize()
        .expect("canonical temp directory");
    let name = format!("yichen-write-audit-20260929-{}-{nonce}", std::process::id());
    let root = temp.join(&name);
    fs::create_dir(&root).expect("exclusive temporary root");
    let root = root.canonicalize().expect("temporary root");
    assert_eq!(root.parent(), Some(temp.as_path()));
    assert_eq!(
        root.file_name().and_then(|value| value.to_str()),
        Some(name.as_str())
    );
    eprintln!("verified isolated audit cleanup root: {}", root.display());
    let mut isolated = IsolatedCluster {
        root,
        manager: None,
    };
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("isolated credential");
    let cluster = isolated.root.join("cluster");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("fresh cluster");
    isolated.manager =
        Some(PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager"));
    let manager = isolated.manager.as_mut().expect("manager");
    manager.start().expect("start isolated PostgreSQL");
    let catalog = manager.database_catalog().expect("isolated catalog");
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("isolated workspace key");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .ensure_workspace_database(&key)
        .expect("isolated database");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migrations"),
        )
        .expect("apply standard formal migrations");
    catalog
        .apply_migrations(
            &target,
            &beichen_governance_migration_set().expect("governance migrations"),
        )
        .expect("apply standard governance migrations");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let governance = PostgresGovernanceStore::new(catalog.connect(&target).expect("governance"));
    let mut inspect = catalog.connect(&target).expect("inspection");
    // Real store bootstrap entry; credential host authentication itself is outside this audit.
    governance
        .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
            yichen_identity_id: "a".repeat(64),
            workspace_id: WORKSPACE.into(),
            person_id: PERSON.into(),
            account_name: "write-audit-root".into(),
            display_name: "Write Audit Root".into(),
            credential_record_id: format!("gcred{}", "a".repeat(32)),
            credential_revision: 1,
            expected_governance_revision: 1,
        })
        .expect("actual installation root bootstrap");

    let cognition = commit(
        &store,
        "audit-cognition-create",
        &request(
            "cognition_records",
            "create",
            None,
            Some(
                json!({"content":"audit cognition", "short_summary":"audit cognition", "domain":"testing", "action_hint":"retain", "score":70}),
            ),
        ),
        "created",
    );
    assert_source(
        &mut inspect,
        "cognition_records",
        "cognition_id",
        &cognition.record_id,
    );
    let projection_request = RuntimeReadRequest {
        workspace_id: WORKSPACE.into(),
        query_text: "audit cognition".into(),
        actor_id: "audit".into(),
        source_id: "qq".into(),
        source_instance_id: "audit".into(),
        fast_map_limit: 4,
        relationship_limit: 20,
        max_output_bytes: 32_768,
    };
    assert_eq!(
        store
            .read_runtime_projection(&projection_request)
            .expect("fast map before retire")
            .fast_map_hits
            .len(),
        1
    );
    assert_sql_content_limit(
        &mut inspect,
        "cognition_records",
        "cognition_id",
        &cognition.record_id,
    );
    let retire = request("cognition_records", "retire", Some(&cognition), None);
    stale(&store, "audit-cognition-stale", retire.clone());
    commit(&store, "audit-cognition-retire", &retire, "retired");
    assert_eq!(
        count(
            &mut inspect,
            "cognition_records",
            "cognition_id",
            &cognition.record_id
        ),
        0
    );
    assert_eq!(
        count(
            &mut inspect,
            "cognition_fast_map",
            "cognition_id",
            &cognition.record_id
        ),
        0
    );
    assert!(
        store
            .read_runtime_projection(&projection_request)
            .expect("fast map after retire")
            .fast_map_hits
            .is_empty()
    );

    for (dataset, start, end) in [
        ("weekly_journals", "2026-08-24", "2026-08-30"),
        ("monthly_journals", "2026-08-01", "2026-08-31"),
        ("yearly_journals", "2026-01-01", "2026-12-31"),
    ] {
        let mut payload = json!({"title":"audit journal", "content":"original audit content", "period_start":start, "period_end":end});
        if dataset == "monthly_journals" {
            payload["last_month_plan_review"] = json!("review");
            payload["new_month_plan"] = json!("plan");
        }
        let created = commit(
            &store,
            &format!("audit-{dataset}-create"),
            &request(dataset, "create", None, Some(payload.clone())),
            "created",
        );
        assert_sql_content_limit(&mut inspect, dataset, "journal_id", &created.record_id);
        payload["content"] = json!("updated audit content");
        let update = request(dataset, "update", Some(&created), Some(payload));
        stale(
            &store,
            &format!("audit-{dataset}-stale-update"),
            update.clone(),
        );
        let updated = commit(
            &store,
            &format!("audit-{dataset}-update"),
            &update,
            "updated",
        );
        assert_source(&mut inspect, dataset, "journal_id", &created.record_id);
        let content: String = inspect.query_one(&format!("SELECT content FROM yichen_xingshi.{dataset} WHERE workspace_id=$1 AND journal_id=$2"), &[&WORKSPACE, &created.record_id]).expect("journal content readback").get(0);
        assert_eq!(content, "updated audit content");
        if dataset == "monthly_journals" {
            let row = inspect.query_one("SELECT last_month_plan_review,new_month_plan FROM yichen_xingshi.monthly_journals WHERE workspace_id=$1 AND journal_id=$2", &[&WORKSPACE, &created.record_id]).expect("monthly fields");
            assert_eq!(row.get::<_, Option<String>>(0).as_deref(), Some("review"));
            assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("plan"));
        }
        let delete = request(dataset, "delete", Some(&updated), None);
        stale(
            &store,
            &format!("audit-{dataset}-stale-delete"),
            delete.clone(),
        );
        commit(
            &store,
            &format!("audit-{dataset}-delete"),
            &delete,
            "deleted",
        );
        assert_eq!(
            count(&mut inspect, dataset, "journal_id", &created.record_id),
            0
        );
    }

    let organization = commit(
        &store,
        "audit-org-create",
        &request(
            "social_organizations",
            "create",
            None,
            Some(json!({"organization_kind":"group", "title":"audit group"})),
        ),
        "created",
    );
    let update = request(
        "social_organizations",
        "update",
        Some(&organization),
        Some(json!({"organization_kind":"group", "title":"updated group", "memo":"audit memo"})),
    );
    stale(&store, "audit-org-stale-update", update.clone());
    let updated = commit(&store, "audit-org-update", &update, "updated");
    let title: String = inspect.query_one("SELECT title FROM yichen_xingshi.social_organizations WHERE workspace_id=$1 AND organization_id=$2", &[&WORKSPACE, &organization.record_id]).expect("organization readback").get(0);
    assert_eq!(title, "updated group");
    let attached = commit(
        &store,
        "audit-membership-attach",
        &request(
            "social_organizations",
            "membership_attach",
            Some(&updated),
            Some(json!({"person_record_id":PERSON, "relation_label":"member"})),
        ),
        "membership_attached",
    );
    let update = request(
        "social_organizations",
        "membership_update",
        Some(&attached),
        Some(
            json!({"person_record_id":PERSON, "relation_label":"organizer", "notes":"updated membership"}),
        ),
    );
    stale(&store, "audit-membership-stale", update.clone());
    let membership_updated = commit(
        &store,
        "audit-membership-update",
        &update,
        "membership_updated",
    );
    let row = inspect.query_one("SELECT relation_label,notes,source_refs_json FROM yichen_xingshi.social_organization_memberships WHERE workspace_id=$1 AND organization_id=$2 AND person_record_id=$3", &[&WORKSPACE, &organization.record_id, &PERSON]).expect("membership readback");
    assert_eq!(row.get::<_, String>(0), "organizer");
    assert_eq!(
        row.get::<_, Option<String>>(1).as_deref(),
        Some("updated membership")
    );
    assert_eq!(row.get::<_, Value>(2), json!([SOURCE]));
    let delete = request(
        "social_organizations",
        "delete",
        Some(&membership_updated),
        None,
    );
    stale(&store, "audit-org-stale-delete", delete.clone());
    commit(&store, "audit-org-delete", &delete, "deleted");
    assert_eq!(
        count(
            &mut inspect,
            "social_organizations",
            "organization_id",
            &organization.record_id
        ),
        0
    );
    assert_eq!(
        count(
            &mut inspect,
            "social_organization_memberships",
            "organization_id",
            &organization.record_id
        ),
        0
    );

    bootstrap_partial_update_preserves_origin(&store, &mut inspect);
    // Clients drop before the cluster guard, including when assertions unwind.
}
