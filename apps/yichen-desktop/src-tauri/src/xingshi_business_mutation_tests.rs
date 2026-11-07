use super::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BootstrapInstallationRootRequest, YICHEN_NATIVE_INGRESS_DOMAIN,
    beichen_governance_migration_set, xingshi_formal_migration_set,
};

struct Cluster(PostgresProcessManager);
impl Drop for Cluster {
    fn drop(&mut self) {
        self.0
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated business fixture");
    }
}

fn trusted_actor(domain: &str, endpoint: &str, account: &str) -> TrustedCognitionContext {
    let context = TrustedCognitionContext::new(
        "native.interaction.main".into(),
        "native-default".into(),
        account.into(),
        "business-fixture-session".into(),
    );
    *context.identity_lookup.lock().unwrap() = Some(TrustedIdentityLookup {
        ingress_domain: domain.into(),
        stable_endpoint: endpoint.into(),
        channel_account_id: account.into(),
        native_server_basis: None,
        native_pdi_basis: None,
    });
    context
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; isolated I-drive PG only, no model or sidecar"]
fn trusted_business_gateway_manages_all_upper_datasets_without_granting_memory_or_stranger_writes()
{
    business_gateway_fixture(false);
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; isolated I-drive PG only, no model or sidecar"]
fn native_directory_approval_uses_real_core_principal_not_workspace_owner() {
    business_gateway_fixture(true);
}

fn business_gateway_fixture(directory_approval_only: bool) {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!(
            "xingshi-business-gateway-{}-{}",
            std::process::id(),
            Utc::now().timestamp_millis()
        ));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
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
        .apply_migrations(&target, &xingshi_formal_migration_set().unwrap())
        .unwrap();
    catalog
        .apply_migrations(&target, &beichen_governance_migration_set().unwrap())
        .unwrap();
    let store = Arc::new(PostgresXingshiFormalStore::new(
        catalog.connect(&target).unwrap(),
    ));
    let governance = Arc::new(PostgresGovernanceStore::new(
        catalog.connect(&target).unwrap(),
    ));
    let mut inspect = catalog.connect(&target).unwrap();
    let owner = "a".repeat(64);
    // Native bindings are bootstrap-owned, not ordinary business channel patches.
    let principal = if directory_approval_only {
        "b".repeat(64)
    } else {
        owner.clone()
    };
    let database = "business-gateway-database";
    let personal = "business-gateway-personal";
    governance
        .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
            yichen_identity_id: principal.clone(),
            workspace_id: database.into(),
            person_id: "PID_BUSINESS_ROOT".into(),
            account_name: "fixture-root".into(),
            display_name: "Fixture Root".into(),
            credential_record_id: "gcred11111111111111111111111111111111".into(),
            credential_revision: 1,
            expected_governance_revision: 1,
        })
        .unwrap();
    let formal =
        crate::xingshi_formal::DesktopXingshiFormalState::new(root.join("artifacts")).unwrap();
    let reader = Mutex::new(Some(XingshiCognitionReaderBinding {
        authenticated_person_id: owner.clone(),
        personal_workspace_id: personal.into(),
        database_workspace_id: database.into(),
        reader: Arc::clone(&store),
        governance: Some(governance),
        offline_recovery_active: Arc::new(AtomicBool::new(false)),
        online_operations: formal.online_operation_tracker(),
    }));
    let gateway = Mutex::new(DesktopToolGateway::new(
        BoundedToolAudit::default(),
        SystemToolClock,
        EmptyTaskQueryPort,
    ));
    let visibility = personal_tool_visibility_with_permissions(
        &owner,
        Some(personal),
        BTreeSet::new(),
        Some(BTreeSet::new()),
    );
    let trusted = trusted_actor(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        &principal,
    );
    let dispatch =
        |id: &str, operation: &str, payload: Value, actor: Option<&TrustedCognitionContext>| {
            dispatch_host_gateway(
                &gateway,
                &reader,
                &CognitionChainDiagnostics::default(),
                &Mutex::new(None),
                &Mutex::new(None),
                &visibility,
                actor,
                None,
                &|| None,
                "0123456789abcdef0123456789abcdef",
                &root.join("unused-tool-delivery.json"),
                &yichen_contracts::SidecarHostRequest {
                    protocol_version: 2,
                    parent_request_id: "business-parent".into(),
                    gateway_request_id: id.into(),
                    operation: operation.into(),
                    payload,
                },
            )
        };
    let call = |id: &str, payload: Value, actor: Option<&TrustedCognitionContext>| {
        dispatch(id, XINGSHI_BUSINESS_MUTATE_OPERATION, payload, actor)
    };
    if directory_approval_only {
        let approval = dispatch(
            "native-directory-approval-facts",
            "beichen.governance.tool_approval_authority",
            json!({}),
            Some(&trusted),
        )
        .unwrap();
        assert_eq!(approval["local_core_approver"], true);
        assert_eq!(approval["actor_person_id"], "PID_BUSINESS_ROOT");
        assert_eq!(approval["read_allowed"], true);
        assert_eq!(approval["write_allowed"], true);
        inspect
            .execute(
                "UPDATE beichen_governance.governance_state
        SET beichen_core_enabled=false,tool_auto_approve=true WHERE singleton",
                &[],
            )
            .unwrap();
        let separate_switches = dispatch(
            "native-directory-separate-switches",
            "beichen.governance.tool_approval_authority",
            json!({}),
            Some(&trusted),
        )
        .unwrap();
        assert_eq!(
            separate_switches["local_core_approver"], true,
            "the native human approver is not the Beichen core-execution switch"
        );
        assert_eq!(separate_switches["automatic_approval_enabled"], true);
        inspect
            .execute(
                "UPDATE beichen_governance.governance_state
        SET beichen_core_enabled=true,tool_auto_approve=false WHERE singleton",
                &[],
            )
            .unwrap();
        assert_eq!(
            dispatch(
                "native-directory-facts-forged",
                "beichen.governance.tool_approval_authority",
                json!({"actor_person_id":"PID_BUSINESS_ROOT"}),
                Some(&trusted)
            ),
            Err("beichen.governance.invalid_request")
        );
        let mut remote_approval = trusted.clone();
        remote_approval.source_adapter = "yichen_framework".into();
        assert_eq!(
            dispatch(
                "remote-directory-approval-facts",
                "beichen.governance.tool_approval_authority",
                json!({}),
                Some(&remote_approval)
            )
            .unwrap()["local_core_approver"],
            false
        );
        let root_modified: i64 = inspect
            .query_one(
                "SELECT updated_at_unix_ms FROM yichen_xingshi.relationship_records
        WHERE workspace_id=$1 AND person_id='PID_BUSINESS_ROOT'",
                &[&database],
            )
            .unwrap()
            .get(0);
        let modified = chrono::DateTime::<Utc>::from_timestamp_millis(root_modified)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        call("native-core-alias-fixture", json!({"dataset":"relationship_records", "action":"update",
        "person_id":"PID_BUSINESS_ROOT", "expected_modified_at":modified,
        "payload":{"channel_identities":[
            {"action":"upsert","ingress_domain":"external_channel",
             "stable_endpoint":"qq:business-fixture","channel_account_id":"90001"}]},
        "reason":"isolated core principal alias fixture", "source_refs":["acceptance:gateway-source"]}), Some(&trusted)).unwrap();
        let native_principal = trusted_actor(
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            &principal,
        );
        assert_ne!(native_principal.actor_external_id, visibility.actor_id);
        let qualified = dispatch(
            "native-core-not-owner",
            "beichen.governance.tool_approval_authority",
            json!({}),
            Some(&native_principal),
        )
        .unwrap();
        assert_eq!(qualified["local_core_approver"], true);
        assert_eq!(qualified["actor_person_id"], "PID_BUSINESS_ROOT");
        assert_eq!(
            store
                .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
                    workspace_id: database.into(),
                    ingress_domain: "external_channel".into(),
                    stable_endpoint: "qq:business-fixture".into(),
                    channel_account_id: "90001".into()
                })
                .unwrap()
                .unwrap()
                .person_id,
            "PID_BUSINESS_ROOT"
        );
        let mut qq_principal = trusted_actor("external_channel", "qq:business-fixture", "90001");
        qq_principal.source_adapter = "napcat.qq.main".into();
        qq_principal.source_instance_id = "qq-fixture".into();
        assert_eq!(
            dispatch(
                "qq-same-core-pid-is-not-local-approval",
                "beichen.governance.tool_approval_authority",
                json!({}),
                Some(&qq_principal)
            )
            .unwrap()["local_core_approver"],
            false
        );
        qq_principal.source_adapter = "native.interaction.main".into();
        qq_principal.source_instance_id = "native-default".into();
        assert_eq!(
            dispatch(
                "native-label-with-qq-lookup-is-not-local-approval",
                "beichen.governance.tool_approval_authority",
                json!({}),
                Some(&qq_principal)
            )
            .unwrap()["local_core_approver"],
            false
        );
        return;
    }
    inspect.execute("INSERT INTO yichen_xingshi.formal_runs
        (run_id,job_id,workspace_id,task_kind,period_key,generation,trigger_kind,status,timezone_name,
         window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,binding_version,
         prompt_bundle_hash,output_contract_version,route_json,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES('gateway-formal-source','gateway-formal-job',$1,'weekly_journal','2026-W35',1,'manual',
               'completed','UTC',1000,2000,'graph',repeat('a',64),1,repeat('b',64),1,'{}',1,1000,2000)",
        &[&database]).unwrap();
    let terminal_error = store
        .cancel_run("gateway-formal-source", "fixture-no-terminal-rewind", 2001)
        .unwrap_err();
    assert_eq!(
        terminal_error.kind(),
        XingshiFormalErrorKind::InvalidTransition
    );
    assert_eq!(
        map_xingshi_business_mutation_error(terminal_error),
        "xingshi.business.action_not_permitted"
    );
    assert_eq!(
        store
            .get_run("gateway-formal-source")
            .unwrap()
            .unwrap()
            .status,
        yichen_xingshi_runtime::FormalRunStatus::Completed
    );
    let mut organization = Value::Null;
    for (dataset, content) in [
        (
            "event_records",
            json!({"summary":"gateway formal event","occurred_week":"2026-W35"}),
        ),
        (
            "cognition_records",
            json!({"content":"gateway cognition","short_summary":"fixture","domain":"testing","action_hint":"retain"}),
        ),
        (
            "temporary_knowledge",
            json!({"content":"gateway knowledge"}),
        ),
        (
            "social_organizations",
            json!({"organization_kind":"group","title":"gateway group"}),
        ),
        (
            "relationship_records",
            json!({"objective_identity_attributes":{},"channel_identities":[],
            "objective_relationships":[],"subjective_relationships":[],"subjective_affinity":0,
            "knowledge_and_experiences":[],"long_term_summary":"gateway contact","occurred_week":"2026-W35"}),
        ),
        (
            "weekly_journals",
            json!({"title":"gateway week","content":"weekly body","period_start":"2026-08-24","period_end":"2026-08-30"}),
        ),
        (
            "monthly_journals",
            json!({"title":"gateway month","content":"monthly body","period_start":"2026-08-01","period_end":"2026-08-31"}),
        ),
        (
            "yearly_journals",
            json!({"title":"gateway year","content":"yearly body","period_start":"2026-01-01","period_end":"2026-12-31"}),
        ),
    ] {
        let mut payload = json!({"dataset":dataset,"action":"create","payload":content,
            "reason":"trusted gateway fixture","source_refs":["acceptance:gateway-source"]});
        let created = call(
            &format!("gateway-{dataset}-create"),
            payload.clone(),
            Some(&trusted),
        )
        .unwrap();
        assert_eq!(created["disposition"], "created");
        assert_eq!(
            call(
                &format!("gateway-{dataset}-create"),
                payload.clone(),
                Some(&trusted)
            )
            .unwrap(),
            created
        );
        if dataset == "event_records" || dataset.ends_with("_journals") {
            let id_column = if dataset == "event_records" {
                "record_id"
            } else {
                "journal_id"
            };
            inspect
                .execute(
                    &format!(
                        "UPDATE yichen_xingshi.{dataset} SET origin_run_id='gateway-formal-source',
                origin_step_id=$3 {} WHERE workspace_id=$1 AND {id_column}=$2",
                        if dataset == "event_records" {
                            ", origin_item_index=0"
                        } else {
                            ""
                        }
                    ),
                    &[&database, &created["record_id"].as_str().unwrap(), &dataset],
                )
                .unwrap();
        }
        payload["action"] = json!("update");
        payload["expected_modified_at"] = created["modified_at"].clone();
        let target_field = if dataset == "relationship_records" {
            "person_id"
        } else {
            "record_id"
        };
        payload[target_field] = created[target_field].clone();
        if dataset == "event_records" {
            inspect.execute("INSERT INTO yichen_xingshi.restore_row_errors
                (workspace_id,table_name,target_key_sha256,target_key_json,source_row_key,source_kind,
                 source_id,operation,error_code,source_row_json,created_at_unix_ms,updated_at_unix_ms)
                VALUES($1,'event_records',repeat('a',64),jsonb_build_object('record_id',$2::text),$2,
                       'baseline','fixture-source','snapshot','fixture.restore_error','{}',1000,1000)",
                &[&database, &created["record_id"].as_str().unwrap()]).unwrap();
            assert_eq!(
                call("gateway-denied-recovery", payload.clone(), Some(&trusted)),
                Err("xingshi.business.restore_error_requires_recovery")
            );
            inspect
                .execute(
                    "DELETE FROM yichen_xingshi.restore_row_errors WHERE workspace_id=$1
                AND table_name='event_records' AND target_key_sha256=repeat('a',64)",
                    &[&database],
                )
                .unwrap();
        }
        let updated = call(
            &format!("gateway-{dataset}-update"),
            payload.clone(),
            Some(&trusted),
        )
        .unwrap();
        assert_eq!(updated["disposition"], "updated");
        assert_eq!(
            call(
                &format!("gateway-{dataset}-stale"),
                payload.clone(),
                Some(&trusted)
            ),
            Err("xingshi.business.state_changed")
        );
        if dataset == "relationship_records" {
            continue;
        }
        if dataset == "social_organizations" {
            organization = updated;
            continue;
        }
        payload["action"] = json!(if dataset == "cognition_records" {
            "retire"
        } else {
            "delete"
        });
        payload["payload"] = Value::Null;
        payload["expected_modified_at"] = updated["modified_at"].clone();
        let terminal_id = format!("gateway-{dataset}-terminal");
        let deleted = call(&terminal_id, payload.clone(), Some(&trusted)).unwrap();
        assert_eq!(
            deleted["disposition"],
            if dataset == "cognition_records" {
                "retired"
            } else {
                "deleted"
            }
        );
        assert_eq!(
            call(&terminal_id, payload.clone(), Some(&trusted)).unwrap(),
            deleted
        );
        payload["reason"] = json!("changed candidate cannot replay an old mutation ID");
        assert_eq!(
            call(&terminal_id, payload, Some(&trusted)),
            Err("xingshi.business.state_changed")
        );
    }
    let stranger_create = json!({"dataset":"relationship_records","action":"create","reason":"fixture stranger",
        "source_refs":["acceptance:gateway-source"],"payload":{"objective_identity_attributes":{},
        "channel_identities":[{"action":"upsert","ingress_domain":"external_channel","stable_endpoint":"qq:business-fixture","channel_account_id":"fixture-stranger"}],
        "objective_relationships":[],"subjective_relationships":[],"subjective_affinity":0,
        "knowledge_and_experiences":[],"long_term_summary":"fixture stranger","occurred_week":"2026-W35"}});
    let stranger = call("gateway-stranger-create", stranger_create, Some(&trusted)).unwrap();
    let denied_actor = trusted_actor(
        "external_channel",
        "qq:business-fixture",
        "fixture-stranger",
    );
    let mut membership = json!({"dataset":"social_organizations","action":"membership_attach",
        "record_id":organization["record_id"],"expected_modified_at":organization["modified_at"],
        "payload":{"person_record_id":stranger["record_id"],"relation_label":"member"},
        "reason":"gateway membership fixture","source_refs":["acceptance:gateway-source"]});
    assert_eq!(
        call(
            "gateway-denied-write",
            membership.clone(),
            Some(&denied_actor)
        ),
        Err("xingshi.business.forbidden")
    );
    assert!(call("gateway-no-trusted-context", membership.clone(), None).is_err());
    let attached = call("gateway-member-attach", membership.clone(), Some(&trusted)).unwrap();
    let mut delete_org = json!({"dataset":"social_organizations","action":"delete",
        "record_id":organization["record_id"],"expected_modified_at":attached["modified_at"],
        "reason":"no implicit member cascade","source_refs":["acceptance:gateway-source"]});
    assert_eq!(
        call(
            "gateway-delete-nonempty-org",
            delete_org.clone(),
            Some(&trusted)
        ),
        Err("xingshi.business.organization_has_members")
    );
    membership["action"] = json!("membership_update");
    membership["expected_modified_at"] = attached["modified_at"].clone();
    membership["payload"]["notes"] = json!("retained until explicit detach");
    let changed = call("gateway-member-update", membership.clone(), Some(&trusted)).unwrap();
    membership["action"] = json!("membership_detach");
    membership["expected_modified_at"] = changed["modified_at"].clone();
    membership["payload"] = json!({"person_record_id":stranger["record_id"]});
    let detached = call("gateway-member-detach", membership, Some(&trusted)).unwrap();
    delete_org["expected_modified_at"] = detached["modified_at"].clone();
    assert_eq!(
        call("gateway-delete-empty-org", delete_org, Some(&trusted)).unwrap()["disposition"],
        "deleted"
    );
    for dataset in [
        "formal_memory",
        "formal_memory_dialogue",
        "relationship_account_bindings",
        "relationship_person_edges",
        "cognition_fast_map",
        "governance_votes",
    ] {
        assert_eq!(
            call(
                &format!("gateway-denied-{dataset}"),
                json!({"dataset":dataset,"action":"delete",
            "record_id":"unwritable","expected_modified_at":"2026-08-01T00:00:00.000Z",
            "reason":"must use real owner","source_refs":["acceptance:gateway-source"]}),
                Some(&trusted)
            ),
            Err("xingshi.business.invalid_request")
        );
    }
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.business_mutation_receipts
        WHERE workspace_id=$1 AND mutation_id=ANY($2)",
                &[
                    &database,
                    &vec![
                        "gateway-denied-write",
                        "gateway-no-trusted-context",
                        "gateway-delete-nonempty-org"
                    ]
                ]
            )
            .unwrap()
            .get::<_, i64>(0),
        0,
        "rejected requests never acquire success receipts"
    );
}
