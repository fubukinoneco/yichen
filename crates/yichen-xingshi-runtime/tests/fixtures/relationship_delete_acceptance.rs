use postgres::Client;
use serde_json::{Value, json};
use yichen_xingshi_runtime::{
    BEICHEN_SELF_PERSON_ID, BusinessMutationReceipt, BusinessMutationRequest,
    PostgresXingshiFormalStore, XingshiFormalErrorKind, runtime_identity_account_key,
};

const WORKSPACE: &str = "workspace-relationship-delete";

fn request(dataset: &str, action: &str, payload: Option<Value>) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: dataset.to_owned(),
        action: action.to_owned(),
        record_id: None,
        person_id: None,
        expected_revision: None,
        expected_modified_at_unix_ms: None,
        payload,
        reason: "isolated relationship-delete fixture".to_owned(),
        source_refs: vec!["acceptance:relationship-delete".to_owned()],
    }
}

fn create_person(
    store: &PostgresXingshiFormalStore,
    key: &str,
    channels: Vec<Value>,
    edges: Vec<Value>,
) -> BusinessMutationReceipt {
    store.mutate_business(WORKSPACE, key, &request("relationship_records", "create", Some(json!({
        "objective_identity_attributes":{"display_name":key}, "channel_identities":channels,
        "objective_relationships":[], "subjective_relationships":[], "subjective_affinity":0,
        "knowledge_and_experiences":[], "long_term_summary":"isolated fixture", "occurred_week":"2026-W35",
        "person_relationships":edges,
    })))).expect("create an ordinary person in the isolated workspace")
}

fn person_request(
    person_id: &str,
    revision: u64,
    action: &str,
    payload: Option<Value>,
) -> BusinessMutationRequest {
    let mut mutation = request("relationship_records", action, payload);
    mutation.person_id = Some(person_id.to_owned());
    mutation.expected_revision = Some(revision);
    mutation
}

fn edge(person_id: &str) -> Value {
    json!({"target_person_id":person_id,"relation_labels":["fixture"],"source_refs":["acceptance:relationship-delete"]})
}

fn expect_blocked(
    store: &PostgresXingshiFormalStore,
    key: &str,
    request: &BusinessMutationRequest,
    code: &str,
) {
    let error = store
        .mutate_business(WORKSPACE, key, request)
        .expect_err("protected or referenced record is not deleted");
    assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidTransition);
    assert_eq!(error.diagnostic_code(), code);
    assert_eq!(
        store.get_business_mutation_receipt(WORKSPACE, key).unwrap(),
        None
    );
}

pub(super) fn assert_relationship_delete(store: &PostgresXingshiFormalStore, inspect: &mut Client) {
    let target = create_person(
        store,
        "delete-target",
        vec![json!({
            "action":"upsert", "ingress_domain":"external_channel", "stable_endpoint":"qq", "channel_account_id":"100025",
        })],
        vec![],
    );
    let target_id = target.person_id.as_deref().unwrap();
    let initial_revision = target.revision.unwrap();
    let stale = person_request(target_id, initial_revision, "delete", None);
    // A different PostgreSQL connection has already changed the locked row
    // when the deletion starts. The old CAS must never delete its new content.
    let mut writer = inspect.transaction().unwrap();
    let updated_revision = writer.query_one(
        "UPDATE yichen_xingshi.relationship_records
         SET long_term_summary='fixture concurrent edit', revision=revision+1, updated_at_unix_ms=revision+1
         WHERE workspace_id=$1 AND person_id=$2 RETURNING revision",
        &[&WORKSPACE, &target_id],
    ).unwrap().get::<_, i64>(0) as u64;
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            start.wait();
            store.mutate_business(WORKSPACE, "delete-stale", &stale)
        });
        start.wait();
        writer.commit().unwrap();
        assert_eq!(
            worker.join().unwrap().unwrap_err().kind(),
            XingshiFormalErrorKind::Conflict
        );
    });
    let mut delete = person_request(target_id, updated_revision, "delete", None);

    let source = create_person(store, "delete-edge-source", vec![], vec![edge(target_id)]);
    let source_pid = source.person_id.as_deref().unwrap();
    expect_blocked(
        store,
        "delete-incoming-projected",
        &delete,
        "xingshi.business.person_delete_incoming_relationship",
    );
    assert_eq!(
        inspect
            .execute(
                "DELETE FROM yichen_xingshi.relationship_person_edges
         WHERE workspace_id=$1 AND source_record_id=$2 AND target_record_id=$3",
                &[&WORKSPACE, &source.record_id, &target.record_id],
            )
            .unwrap(),
        1
    );
    expect_blocked(
        store,
        "delete-incoming-authoritative",
        &delete,
        "xingshi.business.person_delete_incoming_relationship",
    );
    let source_update = person_request(
        source_pid,
        source.revision.unwrap(),
        "update",
        Some(json!({"person_relationships":[]})),
    );
    store
        .mutate_business(WORKSPACE, "delete-clear-incoming", &source_update)
        .unwrap();

    let target_update = person_request(
        target_id,
        updated_revision,
        "update",
        Some(json!({"person_relationships":[edge(source_pid)]})),
    );
    let target_update = store
        .mutate_business(WORKSPACE, "delete-add-outgoing", &target_update)
        .unwrap();
    delete.expected_revision = target_update.revision;
    expect_blocked(
        store,
        "delete-outgoing",
        &delete,
        "xingshi.business.person_delete_outgoing_relationship",
    );
    let target_update = person_request(
        target_id,
        target_update.revision.unwrap(),
        "update",
        Some(json!({"person_relationships":[]})),
    );
    delete.expected_revision = store
        .mutate_business(WORKSPACE, "delete-clear-outgoing", &target_update)
        .unwrap()
        .revision;

    let organization = store
        .mutate_business(
            WORKSPACE,
            "delete-organization",
            &request(
                "social_organizations",
                "create",
                Some(json!({"organization_kind":"group","title":"fixture organization"})),
            ),
        )
        .unwrap();
    let mut membership = request(
        "social_organizations",
        "membership_attach",
        Some(json!({
            "person_record_id":target.record_id,"relation_label":"fixture member",
        })),
    );
    membership.record_id = Some(organization.record_id);
    membership.expected_revision = organization.revision;
    let attached = store
        .mutate_business(WORKSPACE, "delete-membership-attach", &membership)
        .unwrap();
    expect_blocked(
        store,
        "delete-organization-reference",
        &delete,
        "xingshi.business.person_delete_organization_membership",
    );
    membership.action = "membership_detach".to_owned();
    membership.expected_revision = attached.revision;
    membership.payload = Some(json!({"person_record_id":target.record_id}));
    store
        .mutate_business(WORKSPACE, "delete-membership-detach", &membership)
        .unwrap();

    let account_key = runtime_identity_account_key("external_channel", "qq", "100025").unwrap();
    // An inconsistent historical index must not be 'fixed' by deleting the
    // only current owner of its binding. This corrupts only this fixture row.
    assert_eq!(
        inspect
            .execute(
                "UPDATE yichen_xingshi.relationship_records
         SET channel_identity_index_json=jsonb_build_object($3::text,'100025')
         WHERE workspace_id=$1 AND person_id=$2",
                &[&WORKSPACE, &source_pid, &account_key],
            )
            .unwrap(),
        1
    );
    expect_blocked(
        store,
        "delete-duplicate-channel",
        &delete,
        "xingshi.business.person_delete_projection_mismatch",
    );
    assert_eq!(
        inspect
            .execute(
                "UPDATE yichen_xingshi.relationship_records SET channel_identity_index_json='{}'
         WHERE workspace_id=$1 AND person_id=$2",
                &[&WORKSPACE, &source_pid],
            )
            .unwrap(),
        1
    );

    let native_account = "e".repeat(64);
    let native_key =
        runtime_identity_account_key("yichen_native", "beichen-global", &native_account).unwrap();
    assert_eq!(inspect.execute(
        "UPDATE yichen_xingshi.relationship_records
         SET channel_identity_index_json=channel_identity_index_json || jsonb_build_object($3::text,$4::text)
         WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &target_id, &native_key, &native_account],
    ).unwrap(), 1);
    assert_eq!(inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_account_bindings
             (workspace_id,account_key,account_value,record_id,person_id,created_at_unix_ms,updated_at_unix_ms)
         VALUES($1,$2,$3,$4,$5,1,1)",
        &[&WORKSPACE, &native_key, &native_account, &target.record_id, &target_id],
    ).unwrap(), 1);
    expect_blocked(
        store,
        "delete-native-account",
        &delete,
        "xingshi.business.person_delete_native_identity",
    );
    assert_eq!(inspect.execute("DELETE FROM yichen_xingshi.relationship_account_bindings WHERE workspace_id=$1 AND account_key=$2 AND person_id=$3",
        &[&WORKSPACE, &native_key, &target_id]).unwrap(), 1);
    assert_eq!(inspect.execute("UPDATE yichen_xingshi.relationship_records SET channel_identity_index_json=channel_identity_index_json - $3::text
        WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE, &target_id, &native_key]).unwrap(), 1);

    let result = store
        .mutate_business(WORKSPACE, "delete-final", &delete)
        .expect("delete the ordinary unreferenced record and its own matching channel");
    assert_eq!(result.disposition, "deleted");
    assert_eq!(result.revision, None);
    assert_eq!(result.person_id.as_deref(), Some(target_id));
    assert_eq!(result.record_id, target.record_id);
    assert_eq!(
        store
            .mutate_business(WORKSPACE, "delete-final", &delete)
            .unwrap(),
        result
    );
    assert_eq!(
        store
            .get_business_mutation_receipt(WORKSPACE, "delete-final")
            .unwrap(),
        Some(result)
    );
    assert_eq!(
        store
            .mutate_business(WORKSPACE, "delete-later", &delete)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::NotFound
    );
    let retired = inspect.query_one(
        "SELECT lifecycle_status,tombstoned_at_unix_ms IS NOT NULL,
                NOT EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2),
                NOT EXISTS(SELECT 1 FROM yichen_xingshi.relationship_account_bindings WHERE workspace_id=$1 AND person_id=$2),
                EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$3)
         FROM yichen_xingshi.relationship_person_identity_registry WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &target_id, &source_pid],
    ).unwrap();
    assert_eq!(retired.get::<_, String>(0), "tombstoned");
    assert!((1..=4).all(|column| retired.get::<_, bool>(column)));

    store
        .sync_beichen_self_identity(WORKSPACE, "fixture beichen", 1000)
        .unwrap();
    let reserved = person_request(BEICHEN_SELF_PERSON_ID, 1000, "delete", None);
    expect_blocked(
        store,
        "delete-reserved-self",
        &reserved,
        "xingshi.business.person_delete_protected",
    );

    let root = create_person(store, "delete-root-fixture", vec![], vec![]);
    let root_pid = root.person_id.as_deref().unwrap();
    assert_eq!(inspect.execute(
        "INSERT INTO beichen_governance.installation_root_binding(yichen_identity_id,workspace_id,person_id,bound_at)
         VALUES($1,$2,$3,clock_timestamp())",
        &[&"f".repeat(64), &WORKSPACE, &root_pid],
    ).unwrap(), 1);
    let protected = person_request(root_pid, root.revision.unwrap(), "delete", None);
    expect_blocked(
        store,
        "delete-protected-root",
        &protected,
        "xingshi.business.person_delete_protected",
    );
    assert_eq!(inspect.execute(
        "WITH instant AS (SELECT clock_timestamp() AS value)
         INSERT INTO beichen_governance.governance_proposals
             (proposal_id,proposal_kind,requested_by_kind,requested_by_id,candidate_ref,candidate_sha256,
              candidate_byte_length,base_revision,governance_revision,vote_rule,required_approvals,state,created_at,deadline_at)
         SELECT 'relationship-delete-fixture-proposal','persona_update','person',$1,'fixture',$2,
                1,'fixture',1,'strict_two_thirds',1,'pending',value,value + INTERVAL '168 hours' FROM instant",
        &[&source_pid, &"c".repeat(64)],
    ).unwrap(), 1);
    assert_eq!(inspect.execute(
        "INSERT INTO beichen_governance.governance_proposal_voters(proposal_id,principal_kind,principal_id,ordinal)
         VALUES('relationship-delete-fixture-proposal','person',$1,0)",
        &[&root_pid],
    ).unwrap(), 1);
    let current_revision = inspect.query_one("SELECT revision FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2",
        &[&WORKSPACE, &source_pid]).unwrap().get::<_, i64>(0) as u64;
    let protected = person_request(source_pid, current_revision, "delete", None);
    expect_blocked(
        store,
        "delete-active-governance-reference",
        &protected,
        "xingshi.business.person_delete_governance_reference",
    );
}
