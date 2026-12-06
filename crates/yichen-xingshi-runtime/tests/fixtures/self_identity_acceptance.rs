use serde_json::{Value, json};
use yichen_xingshi_runtime::{
    BEICHEN_SELF_PERSON_ID, BusinessMutationRequest, PostgresXingshiFormalStore,
    RuntimeIdentityResolveRequest, STRANGER_GROUP_ID, XingshiFormalErrorKind,
};

const SCOPE: &str = "workspace-beichen-self-acceptance";
const COLLISION_SCOPE: &str = "workspace-beichen-self-existing-pid";

fn resolve(
    store: &PostgresXingshiFormalStore,
    ingress_domain: &str,
    stable_endpoint: &str,
    channel_account_id: &str,
) -> Option<yichen_xingshi_runtime::RuntimeIdentityResolution> {
    store.resolve_runtime_identity(&RuntimeIdentityResolveRequest {
        workspace_id: SCOPE.to_owned(),
        ingress_domain: ingress_domain.to_owned(),
        stable_endpoint: stable_endpoint.to_owned(),
        channel_account_id: channel_account_id.to_owned(),
    }).expect("standard account resolver")
}

fn update(revision: u64, patch: Value) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: "relationship_records".to_owned(),
        action: "update".to_owned(),
        record_id: None,
        person_id: Some(BEICHEN_SELF_PERSON_ID.to_owned()),
        expected_revision: Some(revision),
        expected_modified_at_unix_ms: None,
        payload: Some(patch),
        reason: "isolated self identity test".to_owned(),
        source_refs: vec!["acceptance:self".to_owned()],
    }
}

pub(super) fn assert_self_identity(store: &PostgresXingshiFormalStore, inspect: &mut postgres::Client) {
    let current = || resolve(store, "system_internal", "module:beichen", "beichen:self")
        .expect("fixed account always resolves");
    assert!(store.sync_beichen_self_identity(SCOPE, "Original", 1000).unwrap());
    let initial = current();
    let initial_profile = initial.person_profile.as_ref().unwrap();
    assert_eq!(initial.person_id, BEICHEN_SELF_PERSON_ID);
    assert_eq!(initial.permission_group_id, STRANGER_GROUP_ID);
    assert_eq!(initial_profile.objective_identity_attributes["display_name"], "Original");
    assert!(initial_profile.person_relationships.is_empty());
    assert_eq!(initial_profile.temporary_notes.as_deref(), Some("我自己"));
    assert!(!store.sync_beichen_self_identity(SCOPE, "Original", 1200).unwrap());
    assert_eq!(current().revision, initial.revision);
    assert!(resolve(store, "external_channel", "qq:123456", "123456").is_none());

    let protected = update(initial.revision, json!({"person_relationships": []}));
    assert_eq!(
        store.mutate_business(SCOPE, "self-forbidden-edges", &protected).unwrap_err().kind(),
        XingshiFormalErrorKind::InvalidTransition,
    );
    let protected = update(initial.revision, json!({"objective_identity_attributes": {"display_name": "Other"}}));
    assert!(store.mutate_business(SCOPE, "self-forbidden-name", &protected).is_err());
    let protected = update(initial.revision, json!({"channel_identities": [{
        "action": "remove", "ingress_domain": "system_internal", "stable_endpoint": "module:beichen",
        "channel_account_id": "beichen:self"
    }]}));
    assert!(store.mutate_business(SCOPE, "self-forbidden-remove-default", &protected).is_err());
    assert_eq!(current().revision, initial.revision);

    let patch = json!({"channel_identities": [
        {"action": "upsert", "ingress_domain": "system_internal", "stable_endpoint": "module:beichen",
            "channel_account_id": "beichen:self", "nicknames": ["one", "two"]},
        {"action": "upsert", "ingress_domain": "external_channel", "stable_endpoint": "qq",
            "channel_account_id": "123456", "nicknames": ["QQ nickname"]}
    ]});
    store.mutate_business(SCOPE, "self-allow-nicknames-qq", &update(initial.revision, patch)).unwrap();
    let alias = resolve(store, "external_channel", "qq:123456", "123456").unwrap();
    let alias_profile = alias.person_profile.as_ref().unwrap();
    assert_eq!(alias.person_id, BEICHEN_SELF_PERSON_ID);
    assert_eq!(alias.permission_group_id, STRANGER_GROUP_ID);
    assert_eq!(alias_profile.channel_identities["system_internal:module:beichen"].nicknames, ["one", "two"]);
    assert!(resolve(store, "external_channel", "qq:123456", "QQ nickname").is_none());

    assert!(store.sync_beichen_self_identity(SCOPE, "Renamed", alias.revision + 1).unwrap());
    let renamed = current();
    let renamed_profile = renamed.person_profile.as_ref().unwrap();
    assert_eq!(renamed.person_id, initial.person_id);
    assert_eq!(renamed_profile.objective_identity_attributes["display_name"], "Renamed");
    assert_eq!(renamed_profile.channel_identities, alias_profile.channel_identities);
    assert_eq!(renamed_profile.temporary_notes, initial_profile.temporary_notes);
    let clear = json!({"channel_identities": [{
        "action": "upsert", "ingress_domain": "system_internal", "stable_endpoint": "module:beichen",
        "channel_account_id": "beichen:self", "nicknames": []
    }]});
    store.mutate_business(SCOPE, "self-clear-nicknames", &update(renamed.revision, clear)).unwrap();
    assert!(current().person_profile.unwrap().channel_identities["system_internal:module:beichen"].nicknames.is_empty());

    let create = BusinessMutationRequest {
        action: "create".to_owned(), person_id: None, expected_revision: None,
        payload: Some(json!({
            "occurred_week": "2026-W35",
            "objective_identity_attributes": {"display_name": "Regular person"},
            "channel_identities": [{"action": "upsert", "ingress_domain": "external_channel",
                "stable_endpoint": "qq", "channel_account_id": "987654"}],
            "objective_relationships": [], "subjective_relationships": [],
            "subjective_affinity": 0, "knowledge_and_experiences": [], "long_term_summary": "Acceptance test",
            "person_relationships": [{"target_person_id": BEICHEN_SELF_PERSON_ID,
                "relation_labels": ["knows"], "source_refs": ["acceptance:self"]}]
        })),
        ..update(0, json!({}))
    };
    let other = store.mutate_business(SCOPE, "self-is-valid-edge-target", &create).unwrap();
    assert_ne!(other.person_id.as_deref(), Some(BEICHEN_SELF_PERSON_ID));
    assert_eq!(inspect.query_one(
        "SELECT count(*) FROM yichen_xingshi.relationship_person_edges
         WHERE workspace_id=$1 AND source_record_id=$2 AND target_record_id=$3",
        &[&SCOPE, &other.record_id, &BEICHEN_SELF_PERSON_ID],
    ).unwrap().get::<_, i64>(0), 1);
    let mut claim = create;
    claim.payload.as_mut().unwrap()["channel_identities"] = json!([{
        "action": "upsert", "ingress_domain": "system_internal", "stable_endpoint": "module:beichen",
        "channel_account_id": "beichen:self"
    }]);
    assert!(store.mutate_business(SCOPE, "self-default-cannot-be-claimed", &claim).is_err());

    // A pre-existing registry reservation with no proven host row must not be adopted.
    inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_person_identity_registry
         (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
         VALUES ($1,$2,'current','active',42)",
        &[&COLLISION_SCOPE, &BEICHEN_SELF_PERSON_ID],
    ).unwrap();
    assert_eq!(
        store.sync_beichen_self_identity(COLLISION_SCOPE, "Must not overwrite", 2000).unwrap_err().kind(),
        XingshiFormalErrorKind::Conflict,
    );
    assert_eq!(inspect.query_one(
        "SELECT count(*) FROM yichen_xingshi.relationship_records WHERE workspace_id=$1",
        &[&COLLISION_SCOPE],
    ).unwrap().get::<_, i64>(0), 0);
}
