use super::*;

use std::path::PathBuf;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseProvisionOutcome, DatabaseTarget, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PersonalConversationActorKind, PersonalConversationAdmission, PersonalConversationAuthor,
    PersonalConversationHostBinding, PersonalConversationPrincipal,
    PersonalConversationPublicationReceipt, PersonalConversationPublish,
    PersonalConversationReceipt, ServerConversationError, server_migration_set,
};
use yichen_xingshi_runtime::{
    BindVerifiedPersonalChannelAliasesRequest, BootstrapInstallationRootRequest,
    PostgresGovernanceStore, PostgresXingshiFormalStore,
    RuntimeIdentityResolveRequest, beichen_governance_migration_set, xingshi_formal_migration_set,
};

#[test]
fn workbench_feedback_reproof_cools_completed_pages_but_not_continuations() {
    let now = Instant::now();
    let mut cursor = WorkbenchFeedbackReproofCursor::default();
    assert!(cursor.refresh_due(now));

    cursor.advance(None, now);
    assert!(cursor.cursor.is_none());
    assert_eq!(cursor.refresh_after, Some(now + Duration::from_secs(540)));
    assert!(!cursor.refresh_due(now));
    assert!(!cursor.refresh_due(now + Duration::from_secs(539)));
    assert!(cursor.refresh_due(now + Duration::from_secs(540)));

    cursor.advance(Some("run_next".to_owned()), now + Duration::from_secs(540));
    assert_eq!(cursor.cursor.as_deref(), Some("run_next"));
    assert!(cursor.refresh_after.is_none());
    assert!(cursor.refresh_due(now + Duration::from_secs(540)));

    cursor.advance(None, now + Duration::from_secs(541));
    assert_eq!(cursor.refresh_after, Some(now + Duration::from_secs(1_081)));
    assert!(WorkbenchFeedbackReproofCursor::default().refresh_due(now));
}

#[test]
fn durable_ack_page_and_confirmed_subset_are_exact_not_a_claim_inventory() {
    let message = json!({"route_version":"pdi.desktop.v1","workspace_id":"a".repeat(32),"host_device_id":"b".repeat(32),
        "source_workspace_id":"third-author-workspace","source_device_id":"c".repeat(32),"event_id":"d".repeat(32),
        "account_id":"e".repeat(64),"account_name":"Author","actor_kind":"user","conversation_id":"f".repeat(32),
        "conversation_kind":"group","text":"unchanged","timestamp_ms":1000});
    let route=route_for(&message).unwrap();
    let record=PendingAdmission {run_id:"run_original".to_owned(),route:route.clone(),key:AdmissionAckKey {
        scope_key:"1".repeat(64),event_id:"d".repeat(32),evidence_sha256:digest(&route).unwrap() }};
    let mut page=PendingAdmissions {scope_key:"1".repeat(64),admission_blocked:true,records:vec![record.clone()],next_cursor:Some("more".into())};
    verify_pending(&page,&"1".repeat(64)).unwrap();
    assert_eq!(confirmed_subset(&page.records,&[]).unwrap(),Vec::<Value>::new());
    assert_eq!(confirmed_subset(&page.records,&[record.key.event_id.clone()]).unwrap()[0]["key"]["evidence_sha256"],digest(&route).unwrap());
    assert!(confirmed_subset(&page.records,&["unknown".into()]).is_err());
    assert!(confirmed_subset(&page.records,&[record.key.event_id.clone(),record.key.event_id.clone()]).is_err());
    page.records[0].route["host_device_id"]=json!("0".repeat(32));
    assert!(verify_pending(&page,&"1".repeat(64)).is_err());
    page.records=vec![record.clone(),record];
    assert!(verify_pending(&page,&"1".repeat(64)).is_err());
    assert!(verify_pending(&page,&"2".repeat(64)).is_err());
}

#[test]
fn accepted_outbound_runs_before_ingress_and_both_failures_are_isolated() {
    use std::cell::RefCell;
    for (outbound_error, ingress_error) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let order = RefCell::new(Vec::new());
        let result = run_phases(
            || {
                order.borrow_mut().push("drain_old_output");
                if outbound_error {
                    Err("outbound")
                } else {
                    Ok(())
                }
            },
            || {
                order.borrow_mut().push("settings_profile_alias_new_input");
                if ingress_error {
                    Err("ingress")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(
            *order.borrow(),
            ["drain_old_output", "settings_profile_alias_new_input"]
        );
        assert_eq!(
            result,
            if outbound_error {
                Err("outbound")
            } else if ingress_error {
                Err("ingress")
            } else {
                Ok(())
            }
        );
    }
}

#[test]
fn native_route_and_publication_match_python_v1_golden() {
    let payload = json!({
        "route_version": ROUTE_VERSION, "workspace_id": "a".repeat(32), "host_device_id": "1".repeat(32),
        "source_workspace_id": "local", "source_device_id": "2".repeat(32),
        "account_id": "b".repeat(64), "account_name": "Phone owner", "actor_kind": "user",
        "conversation_id": "c".repeat(32), "conversation_kind": "direct", "event_id": "d".repeat(32),
        "text": "native event", "timestamp_ms": 1790670000000_u64,
    });
    let route = route_for(&payload).unwrap();
    assert_eq!(
        route["event_sha256"],
        "d758d92bfb271ed34084f0373f97e9ae4a46e6bad59bce5876b18d3cd56cd6ed"
    );
    assert_eq!(
        publication_id(&route, "response-fixture-1").unwrap(),
        "pdi-desktop-c47f551de357fbf0c5885e62ca3b479a9094138e9858160224542afae39b9bb2"
    );
    let mut foreign = route.clone();
    foreign["source_workspace_id"] = json!("another");
    assert_ne!(
        publication_id(&foreign, "response-fixture-1").unwrap(),
        publication_id(&route, "response-fixture-1").unwrap()
    );
}

#[test]
fn native_delivery_requires_exact_source_publication_receipt() {
    let publication = PersonalConversationAiPublish {
        publication_id: "publication".into(),
        event_id: "a".repeat(32),
        conversation_id: "b".repeat(32),
        output: json!({}),
        output_sha256: "c".repeat(64),
    };
    let receipt = PersonalConversationPublicationReceipt {
        publication_id: publication.publication_id.clone(),
        receipt_id: "d".repeat(32),
        source_workspace_id: "e".repeat(32),
        source_device_id: "f".repeat(32),
        event_id: publication.event_id.clone(),
        conversation_id: publication.conversation_id.clone(),
        output_sha256: publication.output_sha256.clone(),
    };
    let published = PersonalConversationAiReceipt::Published {
        receipt: receipt.clone(),
    };
    assert!(matching_receipt(
        &published,
        &publication,
        &"e".repeat(32),
        &"f".repeat(32)
    ));
    for key in [
        "publication_id",
        "event_id",
        "conversation_id",
        "output_sha256",
        "source_workspace_id",
        "source_device_id",
    ] {
        let mut value = serde_json::to_value(&receipt).unwrap();
        value[key] = json!("foreign");
        let changed = PersonalConversationAiReceipt::Published {
            receipt: serde_json::from_value(value).unwrap(),
        };
        assert!(
            !matching_receipt(&changed, &publication, &"e".repeat(32), &"f".repeat(32)),
            "{key}"
        );
    }
    assert!(!matching_receipt(
        &PersonalConversationAiReceipt::NotFound {
            publication_id: "publication".into()
        },
        &publication,
        &"e".repeat(32),
        &"f".repeat(32)
    ));
}

struct Admission;
impl PersonalConversationAdmission for Admission {
    type Guard<'a>
        = ()
    where
        Self: 'a;
    fn enter<'a>(
        &'a self,
        _: &PersonalConversationPrincipal,
    ) -> Result<Self::Guard<'a>, ServerConversationError> {
        Ok(())
    }
}

struct RejectedAdmission;
impl PersonalConversationAdmission for RejectedAdmission {
    type Guard<'a>
        = ()
    where
        Self: 'a;
    fn enter<'a>(
        &'a self,
        _: &PersonalConversationPrincipal,
    ) -> Result<Self::Guard<'a>, ServerConversationError> {
        Err(ServerConversationError::native_admission_rejected())
    }
}

fn principal(
    host: &PersonalConversationHostBinding,
    device: &str,
    workspace: &str,
) -> PersonalConversationPrincipal {
    PersonalConversationPrincipal::from_native_authority(
        host.clone(),
        host.person_id().into(),
        device.into(),
        workspace.into(),
        native_device_principal_id(host.person_id(), device).unwrap(),
        "7".repeat(32),
        1,
    )
    .unwrap()
}

fn governance_snapshot(client: &mut postgres::Client, workspace: &str) -> Value {
    json!({
        "relationship": client.query_one("SELECT to_jsonb(r) FROM yichen_xingshi.relationship_records r WHERE workspace_id=$1 AND person_id='PID_PDI_D_ROOT'", &[&workspace]).unwrap().get::<_,Value>(0),
        "bindings": client.query_one("SELECT COALESCE(jsonb_agg(to_jsonb(b) ORDER BY account_key),'[]'::jsonb) FROM yichen_xingshi.relationship_account_bindings b WHERE workspace_id=$1", &[&workspace]).unwrap().get::<_,Value>(0),
        "governance": client.query_one("SELECT revision FROM beichen_governance.governance_state WHERE singleton", &[]).unwrap().get::<_,i64>(0),
        "root": client.query_one("SELECT to_jsonb(r) FROM beichen_governance.installation_root_binding r WHERE singleton", &[]).unwrap().get::<_,Value>(0),
    })
}

fn fixture_publication(
    principal: &PersonalConversationPrincipal,
    event_id: &str,
    conversation_id: &str,
    account_id: &str,
    publication_id: &str,
    sequence: u64,
) -> PersonalConversationAiPublish {
    let session = format!(
        "framework:{}:group:{conversation_id}",
        principal.host().source_workspace_id()
    );
    let output = json!({
        "action_id": format!("sout_{}", &digest(&json!(["pdi.external.action.v1", publication_id])).unwrap()[..32]),
        "case_id": format!("run_{}", &digest(&json!(["pdi.external.case.v1", publication_id])).unwrap()[..32]),
        "connector_id": "yichen.framework.main", "target": { "kind":"group_session", "target_id":session,
            "thread_id":null, "address": {"workspace_id":principal.host().source_workspace_id(),"transport":"personal",
                "conversation_id":conversation_id,"account_id":account_id,"session_id":session,"scope":"group"}, "metadata":{} },
        "output_type":"send_message", "payload_parts":[{
            "part_id":format!("part_{}", &digest(&json!(["pdi.external.part.v1",publication_id,0])).unwrap()[..32]),
            "part_type":"text","content":"Synthetic BOT publication", "asset_ref":null,"attachment":null,"mime_type":null,
            "duration_seconds":null,"size_bytes":null,"alt_text":null,"transcript":null,"metadata":{}
        }], "payload_refs":[], "send_policy":{}, "memory_policy":"write", "tags":[],
        "metadata":{"response_kind":"final","sequence":sequence}
    });
    PersonalConversationAiPublish {
        publication_id: publication_id.into(),
        event_id: event_id.into(),
        conversation_id: conversation_id.into(),
        output_sha256: digest(&output).unwrap(),
        output,
    }
}

#[test]
#[ignore = "approved a02 synthetic cluster only; new f*32 DB, no initdb or existing fixture rewrite"]
fn issued_native_sources_and_atomic_owner_aliases_in_approved_a02_f_database() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_PG_ROOT").expect("approved root"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        root,
        repo.join(".validation/pdi-20261017/pg-c-20261017-a02")
            .canonicalize()
            .unwrap()
    );
    let cluster = root.join("Data").canonicalize().unwrap();
    assert!(cluster.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(cluster.join("PG_VERSION"))
            .unwrap()
            .trim(),
        "17"
    );
    assert!(
        !cluster.join("postmaster.pid").exists(),
        "approved cluster must be formally stopped"
    );
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("approved runtime"))
            .canonicalize()
            .unwrap();
    assert_eq!(
        runtime,
        repo.join("build/yichen-r14-20261017-a04/runtime/postgresql")
            .canonicalize()
            .unwrap()
    );
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).unwrap();
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eprintln!("pdi-d manager_started={:?}", manager.start().unwrap());
        let catalog = manager.database_catalog().unwrap();
        assert_eq!(
            catalog.ensure_workspace_database(&key).unwrap(),
            DatabaseProvisionOutcome::Created,
            "preserve any prior failed f fixture; diagnose in place rather than recreating it"
        );
        let target = DatabaseTarget::workspace(&key);
        for migrations in [
            yichen_jobs::job_migration_set().unwrap(),
            xingshi_formal_migration_set().unwrap(),
            beichen_governance_migration_set().unwrap(),
            server_migration_set().unwrap(),
        ] {
            catalog.apply_migrations(&target, &migrations).unwrap();
        }
        let host = PersonalConversationHostBinding::from_native_profile(
            "a".repeat(64),
            "1".repeat(32),
            "2".repeat(32),
            "f".repeat(32),
        )
        .unwrap();
        let local = principal(&host, host.device_id(), host.source_workspace_id());
        let phone = principal(&host, &"3".repeat(32), "local");
        let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let now = 1790670000000;
        assert!(
            !store
                .personal_stop_accepting(&local, &Admission, now)
                .unwrap()
                .accepting
        );
        let mut consent_inspect = catalog.connect(&target).unwrap();
        for table in [
            "conversation_native_profiles",
            "conversation_actors WHERE actor_kind='ai'",
        ] {
            assert_eq!(
                consent_inspect
                    .query_one(&format!("SELECT count(*) FROM yichen_server.{table}"), &[])
                    .unwrap()
                    .get::<_, i64>(0),
                0
            );
        }
        assert_eq!(
            store
                .personal_set_accepting(&local, &Admission, true, now)
                .err()
                .unwrap()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .personal_stop_accepting(&local, &RejectedAdmission, now)
                .err()
                .unwrap()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            consent_inspect
                .query_one(
                    "SELECT count(*) FROM yichen_server.conversation_actors WHERE actor_kind='ai'",
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        assert_eq!(
            consent_inspect
                .query_one(
                    "SELECT count(*) FROM yichen_server.conversation_native_profiles",
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        eprintln!(
            "pdi-d stop_absent_idempotent_without_ai=passed start_absent_denied=passed admission_denial_not_swallowed=passed"
        );
        let scope = store.personal_initialize(&local, &Admission, now).unwrap();
        for (principal, name) in [(&local, "Host AI"), (&phone, "Phone AI")] {
            store
                .personal_profile_publish(
                    principal,
                    &Admission,
                    &PersonalConversationProfilePublish {
                        revision: "fixture-profile-1".into(),
                        display_name: name.into(),
                        avatar_data_url: None,
                    },
                    now,
                )
                .unwrap();
            store
                .personal_set_accepting(principal, &Admission, true, now)
                .unwrap();
        }
        store.personal_stop_accepting(&local, &Admission, now).unwrap();
        let profile = consent_inspect.query_one("SELECT p.accepting,p.display_name FROM yichen_server.conversation_native_profiles p
            JOIN yichen_server.conversation_actors a ON a.workspace_id=p.workspace_id AND a.actor_id=p.actor_id
            WHERE a.workspace_id=$1 AND a.native_device_id=$2 AND a.native_source_workspace_id=$3",
            &[&scope.scope_id,&host.device_id(),&host.source_workspace_id()]).unwrap();
        assert!(!profile.get::<_, bool>(0));
        assert_eq!(profile.get::<_, String>(1), "Host AI");
        store
            .personal_set_accepting(&local, &Admission, true, now)
            .unwrap();
        eprintln!(
            "pdi-d source_stop_committed=passed profile_preserved=passed"
        );
        let published = store
            .personal_publish(
                &phone,
                &Admission,
                &PersonalConversationPublish {
                    mutation_id: "pdi-d-human-1".into(),
                    conversation_id: scope.public_conversation_id.clone(),
                    body: "Human native fixture".into(),
                    reply_to_message_id: None,
                    author: PersonalConversationAuthor {
                        actor_id: phone.native_principal_id().into(),
                        actor_kind: PersonalConversationActorKind::Human,
                        source_device_id: phone.device_id().into(),
                        source_workspace_id: phone.source_workspace_id().into(),
                        display_name: "Phone owner".into(),
                        avatar_data_url: None,
                    },
                },
                now,
            )
            .unwrap();
        let message_id = match published {
            PersonalConversationReceipt::Published { message, .. } => message.message_id,
            _ => panic!("published"),
        };
        let issued = store
            .personal_pull(&local, &Admission, None, 8, now)
            .unwrap();
        assert_eq!(issued.events.len(), 1);
        let native = store
            .personal_local_event_source(&local, &Admission, &message_id, now)
            .unwrap();
        assert_eq!(native.event(), &issued.events[0]);
        assert_eq!(native.source_workspace_id(), "local");
        assert_eq!(native.device_id(), phone.device_id());
        assert_eq!(native.person_id(), host.person_id());
        assert_eq!(native.event().actor.kind, "user");
        assert_eq!(native.event().actor.account_id, phone.native_principal_id());
        assert!(
            store
                .personal_local_event_source(&phone, &Admission, &message_id, now)
                .is_err(),
            "native source evidence is host-only"
        );
        let mut inspect = catalog.connect(&target).unwrap();
        assert_eq!(
            inspect
                .query_one("SELECT count(*) FROM yichen_server.workspaces", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        assert_eq!(
            inspect
                .query_one("SELECT count(*) FROM yichen_server.members", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        eprintln!("pdi-d exact_human_native_source=passed no_fake_server_owner=passed");
        let governance = PostgresGovernanceStore::new(catalog.connect(&target).unwrap());
        governance
            .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                yichen_identity_id: local.native_principal_id().into(),
                workspace_id: "f".repeat(32),
                person_id: "PID_PDI_D_ROOT".into(),
                account_name: "synthetic-owner".into(),
                display_name: "Synthetic root".into(),
                credential_record_id: format!("gcred{}", "b".repeat(32)),
                credential_revision: 1,
                expected_governance_revision: 1,
            })
            .unwrap();
        let binding = governance
            .try_native_principal_binding_target(&"f".repeat(32), "PID_PDI_D_ROOT")
            .unwrap();
        let mut request = BindVerifiedPersonalChannelAliasesRequest {
            workspace_id: "f".repeat(32),
            person_id: "PID_PDI_D_ROOT".into(),
            framework_workspace_id: host.source_workspace_id().into(),
            host_native_principal_id: local.native_principal_id().into(),
            event_native_principal_id: native.event().actor.account_id.clone(),
            event_id: message_id.clone(),
            expected_relationship_revision: binding.relationship_revision,
            expected_governance_revision: binding.governance_revision,
        };
        let before = governance_snapshot(&mut inspect, &request.workspace_id);
        assert_eq!(
            governance
                .bind_verified_personal_channel_aliases(&request, || Err::<(), ()>(()))
                .err()
                .unwrap()
                .kind(),
            XingshiFormalErrorKind::InvalidTransition
        );
        assert_eq!(
            governance_snapshot(&mut inspect, &request.workspace_id),
            before
        );
        request.expected_governance_revision += 1;
        assert_eq!(
            governance
                .bind_verified_personal_channel_aliases(&request, || Ok(()))
                .err()
                .unwrap()
                .kind(),
            XingshiFormalErrorKind::Conflict
        );
        request.expected_governance_revision -= 1;
        assert_eq!(
            governance_snapshot(&mut inspect, &request.workspace_id),
            before
        );
        inspect.batch_execute("CREATE FUNCTION yichen_xingshi.pdi_d_alias_failure_fixture() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE EXCEPTION 'synthetic alias failure'; END $$;
            CREATE TRIGGER pdi_d_alias_failure_fixture BEFORE INSERT ON yichen_xingshi.relationship_account_bindings
            FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.pdi_d_alias_failure_fixture();").unwrap();
        assert_eq!(
            governance
                .bind_verified_personal_channel_aliases(&request, || Ok(()))
                .err()
                .unwrap()
                .kind(),
            XingshiFormalErrorKind::StorageUnavailable
        );
        assert_eq!(
            governance_snapshot(&mut inspect, &request.workspace_id),
            before,
            "the relationship update and every alias roll back together"
        );
        inspect.batch_execute("DROP TRIGGER pdi_d_alias_failure_fixture ON yichen_xingshi.relationship_account_bindings;
            DROP FUNCTION yichen_xingshi.pdi_d_alias_failure_fixture();").unwrap();
        let receipt = governance
            .bind_verified_personal_channel_aliases(&request, || Ok(()))
            .unwrap();
        request.expected_relationship_revision = receipt.relationship_revision;
        request.expected_governance_revision = receipt.governance_revision;
        assert_eq!(
            governance
                .bind_verified_personal_channel_aliases(&request, || Ok(()))
                .unwrap(),
            receipt
        );
        let formal = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
        for account in [local.native_principal_id(), phone.native_principal_id()] {
            for (domain, endpoint) in [
                (
                    YICHEN_NATIVE_INGRESS_DOMAIN,
                    BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
                ),
                (
                    "external_channel",
                    format!("yichen_framework:{}", host.source_workspace_id()),
                ),
            ] {
                assert_eq!(
                    formal
                        .resolve_runtime_identity(&RuntimeIdentityResolveRequest {
                            workspace_id: request.workspace_id.clone(),
                            ingress_domain: domain.into(),
                            stable_endpoint: endpoint,
                            channel_account_id: account.into(),
                        })
                        .unwrap()
                        .unwrap()
                        .person_id,
                    "PID_PDI_D_ROOT"
                );
            }
        }
        let root = governance.try_installation_root_binding().unwrap().unwrap();
        assert_eq!(root.person_id, "PID_PDI_D_ROOT");
        assert_eq!(root.yichen_identity_id, local.native_principal_id());
        eprintln!(
            "pdi-d pair_alias_cas=passed admission_failure_rollback=passed storage_failure_rollback=passed idempotent=passed original_pid_preserved=passed"
        );
        let phone_events = store
            .personal_pull(&phone, &Admission, None, 8, now)
            .unwrap();
        assert_eq!(phone_events.events[0].event_id, message_id);
        store
            .personal_ack(&phone, &Admission, &[message_id.clone()], now)
            .unwrap();
        let invalid = fixture_publication(
            &phone,
            &message_id,
            &scope.public_conversation_id,
            phone.native_principal_id(),
            "pdi-d-invalid-sequence",
            1_u64 << 63,
        );
        assert_eq!(
            store
                .personal_ai_publish(&phone, &Admission, &invalid, now)
                .err()
                .unwrap()
                .kind(),
            ServerConversationErrorKind::InvalidInput
        );
        let publication = fixture_publication(
            &phone,
            &message_id,
            &scope.public_conversation_id,
            phone.native_principal_id(),
            "pdi-d-bot-publication",
            i64::MAX as u64,
        );
        assert!(matches!(
            store
                .personal_ai_publish(&phone, &Admission, &publication, now)
                .unwrap(),
            PersonalConversationAiReceipt::Published { .. }
        ));
        let events = store
            .personal_pull(&local, &Admission, None, 8, now)
            .unwrap();
        let bot = events
            .events
            .iter()
            .find(|event| event.actor.kind == "bot")
            .unwrap();
        let bot_source = store
            .personal_local_event_source(&local, &Admission, &bot.event_id, now)
            .unwrap();
        assert_eq!(bot_source.event().actor.kind, "bot");
        assert_eq!(bot_source.event().actor.account_id.len(), 32);
        eprintln!(
            "pdi-d bot_not_owner=passed public_sequence_i64_max=passed public_sequence_u64_upper_rejected=passed"
        );
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    eprintln!("pdi-d manager_stopped={stopped:?}");
    stopped.expect("formally stop approved synthetic cluster");
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
