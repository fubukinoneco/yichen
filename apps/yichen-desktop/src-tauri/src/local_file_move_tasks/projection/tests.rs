use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use yichen_contracts::{
    TransferActor, TransferTaskCategory, TransferTaskStatus, UnifiedTransferIdentity,
    canonical_transfer_identity,
};

fn view(
    source: &str,
    task: &str,
    sequence: u64,
    state: UnifiedTransferState,
) -> WorkspaceTransferTaskView {
    WorkspaceTransferTaskView {
        workspace_id: source.into(),
        task: TransferTaskStatus {
            identity: UnifiedTransferIdentity {
                protocol_version: 1,
                source_id: source.into(),
                transfer_id: task.into(),
                idempotency_key: format!("operation-{task}"),
            },
            category: TransferTaskCategory::File,
            direction: TransferDirection::LocalCopy,
            state,
            total_bytes: 20,
            verified_bytes: 8,
            sent_bytes: 8,
            accepted_sequence: sequence,
            revision: 4,
            display_name: Some("Moved directory".into()),
            owner: None,
            can_cancel: false,
            error: None,
        },
        receipt: None,
    }
}

#[test]
fn original_private_and_shared_sources_are_both_visible_without_status_mutation() {
    let scope = LocalTaskOwnerScope {
        principal_id: "native-owner".into(),
        workspace_id: "personal".into(),
    };
    let private = view(
        "personal",
        "private-accepted",
        9,
        UnifiedTransferState::Transferring,
    );
    let shared = view(
        "licensed-host",
        "member-accepted",
        10,
        UnifiedTransferState::EffectUncertain,
    );
    let before = serde_json::to_value((&private, &shared)).unwrap();
    let page = merge_page(&scope, vec![vec![private.clone()], vec![shared.clone()]], 2).unwrap();
    assert!(!page.has_more);
    assert_eq!(page.tasks.len(), 2);
    assert_eq!(page.tasks[0].task_ref, "member-accepted");
    assert_eq!(page.tasks[0].state, "effect_uncertain");
    assert_eq!(page.tasks[0].terminal, Some(false));
    assert_eq!(page.tasks[1].task_ref, "private-accepted");
    for projection in &page.tasks {
        assert_eq!(projection.workspace_id, "personal");
        assert!(projection.available_actions.is_empty());
        assert!(projection.owner_detail.is_none());
        let reference = StandardTaskReference {
            schema_version: 1,
            provider_id: projection.provider_id.clone(),
            type_id: projection.type_id.clone(),
            task_ref: projection.task_ref.clone(),
            owner_locator: projection.owner_locator.clone(),
        };
        let (original, other) = if projection.task_ref == "member-accepted" {
            (&shared.task.identity, &private.task.identity)
        } else {
            (&private.task.identity, &shared.task.identity)
        };
        let locator = reference_locator(&reference).unwrap();
        assert_eq!(
            locator.for_source(&original.source_id).unwrap().as_ref(),
            Some(original)
        );
        assert!(locator.for_source(&other.source_id).unwrap().is_none());
    }
    assert_eq!(serde_json::to_value((&private, &shared)).unwrap(), before);
    let limited = merge_page(&scope, vec![vec![private], vec![shared]], 1).unwrap();
    assert!(limited.has_more);
    assert_eq!(limited.tasks.len(), 1);
}

fn reference(projection: &StandardTaskProjection) -> StandardTaskReference {
    StandardTaskReference {
        schema_version: 1,
        provider_id: projection.provider_id.clone(),
        type_id: projection.type_id.clone(),
        task_ref: projection.task_ref.clone(),
        owner_locator: projection.owner_locator.clone(),
    }
}

#[test]
fn locator_preserves_longest_original_key_and_distinguishes_source_and_actor_tasks() {
    let scope = LocalTaskOwnerScope {
        principal_id: "native-owner".into(),
        workspace_id: "personal".into(),
    };
    let operation = "o".repeat(128);
    let mut longest = view("personal", "accepted", 1, UnifiedTransferState::Queued);
    longest.task.identity.source_id = "s".repeat(128);
    longest.workspace_id = longest.task.identity.source_id.clone();
    longest.task.identity.transfer_id = "t".repeat(128);
    longest.task.identity.idempotency_key = operation.clone();
    let projection = project(&scope, &longest).unwrap();
    assert_eq!(projection.owner_locator.as_ref().unwrap().len(), 239);
    let locator = reference_locator(&reference(&projection)).unwrap();
    assert_eq!(
        locator.for_source(&longest.workspace_id).unwrap().unwrap(),
        longest.task.identity
    );
    assert!(locator.for_source("not-captured-source").unwrap().is_none());

    let owner = TransferActor::LocalCaller {
        caller_id: "native-owner".into(),
        device_id: "native-device".into(),
    };
    let member = TransferActor::ServerMember {
        member_id: "native-owner".into(),
        device_id: "native-device".into(),
    };
    let other_member = TransferActor::ServerMember {
        member_id: "other-member".into(),
        device_id: "native-device".into(),
    };
    let identities = [
        canonical_transfer_identity("personal", &owner, &operation).unwrap(),
        canonical_transfer_identity("licensed-host", &member, &operation).unwrap(),
        canonical_transfer_identity("licensed-host", &other_member, &operation).unwrap(),
    ];
    assert_ne!(identities[0].transfer_id, identities[1].transfer_id);
    assert_ne!(identities[1].transfer_id, identities[2].transfer_id);
    let mut references = Vec::new();
    for identity in &identities {
        let mut original = view(
            &identity.source_id,
            &identity.transfer_id,
            1,
            UnifiedTransferState::Queued,
        );
        original.task.identity = identity.clone();
        let projected = project(&scope, &original).unwrap();
        assert_eq!(projected.task_ref, identity.transfer_id);
        let reference = reference(&projected);
        let locator = reference_locator(&reference).unwrap();
        assert_eq!(
            locator.for_source(&identity.source_id).unwrap().as_ref(),
            Some(identity)
        );
        assert!(locator.for_source("not-captured-source").unwrap().is_none());
        references.push(reference);
    }
    assert_ne!(references[0].owner_locator, references[1].owner_locator);
    assert_eq!(references[1].owner_locator, references[2].owner_locator);
    assert_ne!(references[1].task_ref, references[2].task_ref);
}

#[test]
fn malformed_locators_fail_before_any_original_source_can_be_queried() {
    let scope = LocalTaskOwnerScope {
        principal_id: "native-owner".into(),
        workspace_id: "personal".into(),
    };
    let original = view("personal", "accepted", 1, UnifiedTransferState::Queued);
    let projected = project(&scope, &original).unwrap();
    let valid = reference(&projected);
    let hint = valid
        .owner_locator
        .as_ref()
        .unwrap()
        .split(':')
        .nth(1)
        .unwrap();
    let encoded = URL_SAFE_NO_PAD.encode(original.task.identity.idempotency_key.as_bytes());
    let non_ascii = String::from_utf8(vec![0xc3, 0xa9].repeat(64)).unwrap();
    for value in [
        format!("m2:{hint}:{encoded}"),
        format!("m1:A{}:{encoded}", &hint[1..]),
        format!("m1:{}:{encoded}", &hint[..63]),
        format!("m1:{hint}:{encoded}:extra"),
        format!("m1:{hint}:"),
        format!(
            "m1:{hint}:{}",
            URL_SAFE_NO_PAD.encode("o".repeat(129).as_bytes())
        ),
        format!("m1:{hint}:{}", URL_SAFE_NO_PAD.encode(non_ascii.as_bytes())),
        format!("m1:{hint}:{}", URL_SAFE_NO_PAD.encode(b"invalid operation")),
        format!("m1:{hint}:{}", URL_SAFE_NO_PAD.encode([0xff])),
        format!("m1:{hint}:Zh"),
        format!("m1:{hint}:{encoded}="),
        r#"{"source_id":"personal","operation_id":"operation-accepted"}"#.into(),
    ] {
        let mut invalid = valid.clone();
        invalid.owner_locator = Some(value);
        assert!(matches!(
            reference_locator(&invalid),
            Err(StandardTaskProviderError::InvalidRequest)
        ));
    }
    let mut invalid = valid.clone();
    invalid.owner_locator = None;
    assert!(matches!(
        reference_locator(&invalid),
        Err(StandardTaskProviderError::InvalidRequest)
    ));
    invalid = valid.clone();
    invalid.task_ref = "t".repeat(129);
    assert!(matches!(
        reference_locator(&invalid),
        Err(StandardTaskProviderError::InvalidRequest)
    ));
    for operation in ["o".repeat(129), non_ascii] {
        let mut invalid = original.clone();
        invalid.task.identity.idempotency_key = operation;
        assert!(matches!(
            project(&scope, &invalid),
            Err(StandardTaskProviderError::InvalidProjection)
        ));
    }
}

#[test]
fn prepared_without_real_acceptance_is_not_a_standard_task_and_completion_requires_receipt() {
    let scope = LocalTaskOwnerScope {
        principal_id: "owner".into(),
        workspace_id: "personal".into(),
    };
    let mut accepted = view("personal", "accepted", 1, UnifiedTransferState::Queued);
    assert_eq!(project(&scope, &accepted).unwrap().terminal, Some(false));
    accepted.task.accepted_sequence = 0;
    assert!(project(&scope, &accepted).is_err());
    accepted.task.accepted_sequence = 1;
    accepted.task.state = UnifiedTransferState::Completed;
    assert!(project(&scope, &accepted).is_err());
    accepted.task.state = UnifiedTransferState::Failed;
    assert_eq!(project(&scope, &accepted).unwrap().terminal, Some(true));
    accepted.task.direction = TransferDirection::Download;
    assert!(project(&scope, &accepted).is_err());
    accepted.task.direction = TransferDirection::LocalCopy;
    accepted.task.display_name = Some("long-name".repeat(64));
    assert_eq!(project(&scope, &accepted).unwrap().title, "Move");
}
