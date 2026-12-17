use std::collections::BTreeSet;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use yichen_contracts::*;
use yichen_interconnect::client::{capability_request, capability_result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    version: u16,
    remote_protocol_version: RemoteProtocolVersion,
    scenario: Value,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    name: String,
    required_capability: String,
    request: WorkspaceRemoteCapabilityInvokeRequest,
    response_data: Value,
    wire_idempotency: Option<IdempotencyContext>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    capabilities: ConversationGuestMediaCapabilitiesV1,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    receipt: Option<ServerConversationGuestAiPublishResult>,
}

fn roundtrip<T: DeserializeOwned + Serialize>(value: &Value) -> T {
    let typed = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&typed).unwrap(), value);
    typed
}

#[test]
fn server_guest_publication_parts_v1_matches_golden_without_new_wire_fields() {
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/server_guest_publication_parts_v1.json"
    ))
    .unwrap();
    let fixed: Vec<String> = serde_json::from_value(fixture["example_batch_ids"].clone()).unwrap();
    let derived: Vec<String> = serde_json::from_value(fixture["desktop_batch_ids"].clone()).unwrap();
    let response_id = fixture["desktop_response_id"].as_str().unwrap();
    for batch in [&fixed, &derived] {
        for (ordinal, id) in batch.iter().enumerate() {
            let part = ConversationGuestPublicationPartId::parse(id).unwrap();
            assert_eq!(part.is_final(), ordinal + 1 == batch.len());
            assert_eq!(part.batch_ids().collect::<Vec<_>>(), *batch);
        }
    }
    for (ordinal, id) in derived.iter().enumerate() {
        assert_eq!(
            ConversationGuestPublicationPartId::for_response(response_id, 3, ordinal as u16)
                .as_deref(),
            Some(id.as_str())
        );
    }
    assert!(ConversationGuestPublicationPartId::for_response(response_id, 40, 39).is_some());
    for id in fixture["non_batch_ids"].as_array().unwrap() {
        assert!(ConversationGuestPublicationPartId::parse(id.as_str().unwrap()).is_none());
    }
    let publication: ConversationGuestMediaPublishRequestV1 = roundtrip(&fixture["publish_arguments"]);
    let receipt: ConversationGuestMediaReceiptRequestV1 = roundtrip(&fixture["receipt_arguments"]);
    publication.validate().unwrap();
    receipt.validate().unwrap();
    assert_eq!(fixture["publish_action"], CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION);
    assert_eq!(fixture["receipt_action"], CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION);
    assert_eq!(publication.publication_id, derived[0]);
    assert_eq!(publication.source_workspace_id, receipt.source_workspace_id);
    assert_eq!(publication.actor_id, receipt.actor_id);
    assert_eq!(publication.conversation_id, receipt.conversation_id);
    assert_eq!(publication.publication_id, receipt.publication_id);
    let old_part_id = format!("{response_id}:part:0");
    assert_eq!(publication.content, ConversationContentV1::from_legacy_text(&old_part_id, &publication.text));
    assert_eq!(publication.content.fingerprint().unwrap(), receipt.content_sha256);
}

fn assert_wire(fixture: &Fixture, original: &Value, owner_member_id: &str) -> BTreeSet<String> {
    // An invented session supplies only local envelope correlation, never a real credential.
    let session = RemoteAuthenticatedSession {
        schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: "synthetic-fixture-session".into(),
        kind: RemoteAuthenticatedSessionKind::ServerMember,
        server_id: Some("0".repeat(32)),
        workspace_id: fixture.steps[0].request.workspace_id.clone(),
        person_id: "0".repeat(64),
        device_id: "f".repeat(32),
        member_id: Some(owner_member_id.into()),
        granted_capabilities: mobile_server_member_capabilities(),
        policy_generation: 1,
        created_at_unix_ms: 1_000,
        idle_expires_at_unix_ms: 2_000,
        expires_at_unix_ms: 3_000,
    };
    session.validate().unwrap();
    let mut read_only = session.clone();
    read_only
        .granted_capabilities
        .retain(|capability| capability != "conversation.write");

    let mut seen = BTreeSet::new();
    let mut mutation_keys = BTreeSet::new();
    for (index, step) in fixture.steps.iter().enumerate() {
        let invocation = &step.request;
        let spec = mobile_server_guest_operation(&invocation.action).unwrap();
        assert!(mobile_server_member_operation(&invocation.action).is_none());
        assert_eq!(spec.kind, MobileOperationKind::Capability);
        assert_eq!(spec.content_id, invocation.content_id);
        assert_eq!(spec.effect, invocation.effect);
        assert_eq!(spec.required_capability, step.required_capability);
        seen.insert(invocation.action.clone());

        let read = invocation.effect == RemoteRequestEffect::ReadOnly;
        let caller = if read { &read_only } else { &session };
        let request =
            capability_request(invocation, caller, spec.required_capability, 1_100).unwrap();
        assert_eq!(request.protocol_version, fixture.remote_protocol_version);
        assert_eq!(
            request.operation,
            WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
        );
        assert_eq!(request.payload, original["steps"][index]["request"]);
        assert_eq!(request.idempotency, step.wire_idempotency);
        if let Some(idempotency) = &request.idempotency {
            assert!(!read);
            assert!(mutation_keys.insert(idempotency.key.clone()));
            assert_eq!(
                invocation.arguments["mutation_id"].as_str(),
                Some(idempotency.key.as_str())
            );
            assert_eq!(spec.recovery, MobileOperationRecovery::NeverReplay);
            assert_eq!(
                capability_request(invocation, &read_only, spec.required_capability, 1_100)
                    .unwrap_err(),
                "remote.capability_forbidden"
            );
        } else {
            assert!(read);
            assert_eq!(spec.recovery, MobileOperationRecovery::ReadOnlyOnce);
        }

        let response = RemoteWireResponse::Session {
            response: Box::new(RemoteResponseEnvelope {
                protocol_version: request.protocol_version,
                trace: request.trace.clone(),
                request_id: request.request_id.clone(),
                server_time_unix_ms: 1_101,
                outcome: RemoteResponseOutcome::Succeeded {
                    data: json!({
                        "content_id":invocation.content_id, "action":invocation.action,
                        "data":step.response_data,
                    }),
                },
                idempotency: request.idempotency.as_ref().map(|binding| {
                    IdempotencyResult::new(binding.key.clone(), IdempotencyResultOrigin::Executed)
                        .unwrap()
                }),
            }),
        };
        let wire: RemoteWireResponse = roundtrip(&serde_json::to_value(response).unwrap());
        let result = capability_result(&request, invocation, wire).unwrap();
        assert_eq!(result.data, step.response_data);
    }
    seen
}

fn assert_issued_and_acked(
    source_step: &Step,
    ack_step: &Step,
    delivery: &ServerConversationGuestAiDelivery,
    registered_actor: &ServerConversationGuestAiActor,
) -> ConversationGuestMediaSourceV1 {
    let source: ConversationGuestMediaSourceRequestV1 = roundtrip(&source_step.request.arguments);
    let body: ConversationGuestMediaSourceV1 = roundtrip(&source_step.response_data);
    source.validate().unwrap();
    body.validate().unwrap();
    assert_eq!(source, body.request);
    assert_eq!(source.actor_id, registered_actor.actor_id);
    assert_eq!(
        source.source_workspace_id,
        registered_actor.source_workspace_id
    );
    assert_eq!(source.conversation_id, delivery.message.thread_id);
    assert_eq!(source.message_id, delivery.message.message_id);
    assert_eq!(
        source.workspace_event_sequence,
        delivery.message.workspace_event_sequence
    );
    assert_eq!(body.content.legacy_body(), delivery.message.body_text);

    let ack: ServerConversationGuestAiAckRequest = roundtrip(&ack_step.request.arguments);
    let result: ServerConversationGuestAiAckResult = roundtrip(&ack_step.response_data);
    ack.validate().unwrap();
    result.validate().unwrap();
    assert_eq!(ack.actor_id, source.actor_id);
    assert_eq!(ack.source_workspace_id, source.source_workspace_id);
    assert_eq!(ack.sequence, source.workspace_event_sequence);
    assert_eq!(result.actor_id, ack.actor_id);
    assert_eq!(result.watermark, ack.sequence);
    body
}

#[test]
fn server_mobile_guest_v1_matches_wire_and_exact_receipt_golden() {
    let original: Value =
        serde_json::from_str(include_str!("fixtures/server_mobile_guest_v1.json")).unwrap();
    let fixture: Fixture = serde_json::from_value(original.clone()).unwrap();
    assert_eq!(fixture.version, 1);
    assert_eq!(
        fixture.remote_protocol_version,
        RemoteProtocolVersion::new(0, 1)
    );
    assert_eq!(
        fixture
            .steps
            .iter()
            .map(|step| step.name.as_str())
            .collect::<Vec<_>>(),
        [
            "probe",
            "register_enabled",
            "pull",
            "source_public",
            "ack_public",
            "source_direct",
            "ack_direct",
            "register_disabled",
            "receipt_before_publication",
            "publish_accepted_after_disable",
            "receipt_after_publication",
        ]
    );
    let [
        probe,
        register,
        pull,
        source_public,
        ack_public,
        source_direct,
        ack_direct,
        off,
        pending,
        publish,
        receipt,
    ] = fixture.steps.as_slice()
    else {
        panic!("fixed guest relay vector")
    };
    let owner_member_id = fixture.scenario["owner_member_id"].as_str().unwrap();
    assert_eq!(
        assert_wire(&fixture, &original, owner_member_id),
        [
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
            CONVERSATION_GUEST_AI_REGISTER_ACTION,
            CONVERSATION_GUEST_AI_PULL_ACTION,
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
            CONVERSATION_GUEST_AI_ACK_ACTION,
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
    );
    assert_eq!(probe.request.arguments, json!({}));
    let advertised: Probe = roundtrip(&probe.response_data);
    advertised.capabilities.validate().unwrap();
    assert_eq!(
        advertised.capabilities,
        ConversationGuestMediaCapabilitiesV1::default()
    );

    let registration: ServerConversationGuestAiRegisterRequest =
        roundtrip(&register.request.arguments);
    let admitted: ServerConversationGuestAiRegisterResult = roundtrip(&register.response_data);
    registration.validate().unwrap();
    admitted.validate().unwrap();
    assert!(registration.enabled && admitted.actor.enabled);
    assert_eq!(admitted.actor.owner_member_id, owner_member_id);
    assert_ne!(admitted.actor.actor_id, owner_member_id);
    assert_eq!(
        admitted.actor.source_workspace_id,
        registration.source_workspace_id
    );
    assert_eq!(admitted.actor.display_name, registration.display_name);
    assert_eq!(admitted.actor.avatar_data_url, registration.avatar_data_url);

    let request: ServerConversationGuestAiPullRequest = roundtrip(&pull.request.arguments);
    let incoming: ServerConversationGuestAiPullResult = roundtrip(&pull.response_data);
    request.validate().unwrap();
    incoming.validate().unwrap();
    assert_eq!(
        request.source_workspace_id,
        admitted.actor.source_workspace_id
    );
    assert_eq!(incoming.actor_id, admitted.actor.actor_id);
    assert_eq!(incoming.watermark, admitted.watermark);
    let [public, direct] = incoming.deliveries.as_slice() else {
        panic!("two issued events")
    };
    for event in [public, direct] {
        assert_eq!(event.author_kind, ServerConversationIngressAuthorKind::User);
        assert_eq!(event.message.author_role_kind, ServerRoleKind::Member);
        assert_ne!(event.message.author_member_id, admitted.actor.actor_id);
    }
    assert_ne!(public.message.thread_id, direct.message.thread_id);
    assert!(public.group && !public.local_owner);
    assert!(!direct.group && direct.local_owner);
    assert_eq!(direct.message.author_member_id, owner_member_id);
    let public_body = assert_issued_and_acked(source_public, ack_public, public, &admitted.actor);
    assert_eq!(
        public_body.content,
        ConversationContentV1::from_legacy_text(
            &public.message.message_id,
            &public.message.body_text,
        )
    );
    let direct_body = assert_issued_and_acked(source_direct, ack_direct, direct, &admitted.actor);
    assert_eq!(direct_body.content.parts.len(), 2);

    // Scenario expectations are for the consumer's trigger and relay tests, not a PG/Core execution claim.
    let public_rule = &fixture.scenario["public_room_message"];
    assert_eq!(public_rule["message_id"], public.message.message_id);
    assert_eq!(public_rule["group_require_trigger"], true);
    assert_eq!(public_rule["group_regex_triggers"], json!([]));
    assert!(
        !public
            .message
            .body_text
            .contains(&format!("@{}", registration.display_name))
    );
    assert_eq!(public_rule["expected_local_reply"], false);

    let disable: ServerConversationGuestAiRegisterRequest = roundtrip(&off.request.arguments);
    let disabled: ServerConversationGuestAiRegisterResult = roundtrip(&off.response_data);
    disable.validate().unwrap();
    disabled.validate().unwrap();
    assert!(!disable.enabled && !disabled.actor.enabled);
    assert_eq!(
        disable.source_workspace_id,
        registration.source_workspace_id
    );
    assert_eq!(disable.display_name, registration.display_name);
    assert_eq!(disable.avatar_data_url, registration.avatar_data_url);
    assert_eq!(
        disabled.actor,
        ServerConversationGuestAiActor {
            enabled: false,
            ..admitted.actor.clone()
        }
    );
    assert_eq!(disabled.watermark, direct.message.workspace_event_sequence);
    assert_eq!(
        fixture.scenario["after_disable"]["new_pull_error"],
        "remote.capability_forbidden"
    );
    assert_eq!(
        fixture.scenario["after_disable"]["expected_publish_of_already_accepted_reply"],
        true
    );

    let reply_context = &fixture.scenario["accepted_direct_message"];
    assert_eq!(reply_context["message_id"], direct.message.message_id);
    assert_eq!(
        reply_context["workspace_event_sequence"],
        direct.message.workspace_event_sequence
    );
    assert_eq!(reply_context["expected_local_reply"], true);
    assert_eq!(reply_context["explicit_reply_reference_on_wire"], false);
    let publication: ConversationGuestMediaPublishRequestV1 = roundtrip(&publish.request.arguments);
    let written: ServerConversationGuestAiPublishResult = roundtrip(&publish.response_data);
    publication.validate().unwrap();
    written.validate().unwrap();
    assert_eq!(publication.actor_id, direct_body.request.actor_id);
    assert_eq!(
        publication.source_workspace_id,
        direct_body.request.source_workspace_id
    );
    assert_eq!(
        publication.conversation_id,
        direct_body.request.conversation_id
    );
    assert_ne!(publication.conversation_id, public.message.thread_id);
    assert_ne!(written.message_id, direct.message.message_id);
    assert!(
        publication
            .content
            .parts
            .iter()
            .all(|part| matches!(part, ConversationContentPartV1::Text { .. }))
    );
    assert_eq!(publication.content.legacy_body(), publication.text);
    let mut unsupported_reference = publish.request.arguments.clone();
    unsupported_reference["reply_to_message_id"] = json!(direct.message.message_id);
    assert!(
        serde_json::from_value::<ConversationGuestMediaPublishRequestV1>(unsupported_reference)
            .is_err()
    );

    let lookup: ConversationGuestMediaReceiptRequestV1 = roundtrip(&receipt.request.arguments);
    lookup.validate().unwrap();
    assert_eq!(lookup.source_workspace_id, publication.source_workspace_id);
    assert_eq!(lookup.actor_id, publication.actor_id);
    assert_eq!(lookup.conversation_id, publication.conversation_id);
    assert_eq!(lookup.publication_id, publication.publication_id);
    assert_eq!(
        lookup.content_sha256,
        publication.content.fingerprint().unwrap()
    );
    let same_legacy_text =
        ConversationContentV1::from_legacy_text(&written.message_id, &publication.text);
    assert_eq!(same_legacy_text.legacy_body(), publication.text);
    assert_ne!(
        same_legacy_text.fingerprint().unwrap(),
        lookup.content_sha256
    );
    assert_eq!(pending.request, receipt.request);
    assert!(
        roundtrip::<Receipt>(&pending.response_data)
            .receipt
            .is_none()
    );
    assert_eq!(
        roundtrip::<Receipt>(&receipt.response_data).receipt,
        Some(written)
    );
}
