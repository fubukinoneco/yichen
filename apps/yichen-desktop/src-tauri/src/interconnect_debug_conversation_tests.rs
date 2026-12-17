use super::*;
use serde_json::json;

fn media() -> Value {
    json!({"version":1,"media_id":"a".repeat(32),"sha256":"b".repeat(64),
        "byte_length":123,"mime_type":"image/png","width":16,"height":12,"animated":false})
}

fn content() -> yichen_contracts::ConversationContentV1 {
    serde_json::from_value(json!({"version":1,"parts":[
        {"kind":"text","part_id":"first","text":"never_export_first_body"},
        {"kind":"attachment","part_id":"image","attachment":{
            "media_ref":media(),"display_name":"never_export_image.png","metadata":{}}},
        {"kind":"text","part_id":"tail","text":"never_export_tail_body"}
    ]}))
    .unwrap()
}

fn message(sequence: u64, text: &str) -> Value {
    json!({"message_id":format!("{sequence:032x}"),"thread_id":"3".repeat(32),
        "author_member_id":"4".repeat(32),"author_display_name":"never_export_owner",
        "author_role_id":"member","author_role_label":"Member","author_role_kind":"member",
        "reply_to_message_id":"5".repeat(32),"body_text":text,"thread_sequence":sequence,
        "workspace_event_sequence":sequence,"created_at_unix_ms":1})
}

fn thread(sequence: u64) -> Value {
    json!({"thread_id":"3".repeat(32),"kind":"public_room","display_name":"never_export_room",
        "peer_member_id":null,"peer_role_id":null,"peer_role_label":null,
        "latest_thread_sequence":sequence,"latest_workspace_event_sequence":sequence,
        "last_read_thread_sequence":0,"unread_count":sequence,"last_message_preview":"never_export_preview",
        "updated_at_unix_ms":1})
}

fn request(
    action: &str,
    effect: RemoteRequestEffect,
    arguments: Value,
) -> WorkspaceRemoteCapabilityInvokeRequest {
    WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: "6".repeat(32),
        content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
        action: action.into(),
        effect,
        idempotency_key: (effect == RemoteRequestEffect::Mutation).then(|| "7".repeat(32)),
        arguments,
    }
}

fn response(action: &str, data: Value) -> WorkspaceRemoteCapabilityInvokeResult {
    WorkspaceRemoteCapabilityInvokeResult {
        content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
        action: action.into(),
        data,
    }
}

#[test]
fn setup_isolation_matches_the_correct_candidate_and_refuses_default_or_other_roots() {
    let current_root = std::env::current_dir().unwrap();
    let candidate = current_root.join("sealed-qa-receipt-fixture");
    let installation = candidate.join("installed-baseline");
    let data = candidate.join("qa-guest/data");
    let path = installation.to_str().unwrap();
    let digest = format!(
        "{:x}",
        Sha256::digest(path.strip_prefix(r"\\?\").unwrap_or(path).to_lowercase())
    );
    let id = format!(
        "{}{}",
        crate::LOCAL_TEST_INSTANCE_IDENTIFIER_PREFIX,
        &digest[..16]
    );
    assert!(candidate_layout_matches(&id, &installation, &data));
    assert!(!candidate_layout_matches(&id, &installation, &candidate.join("personal/data")));
    assert!(!candidate_layout_matches(
        &id,
        &installation,
        &installation.join("data")
    ));
    assert!(!candidate_layout_matches(
        &id,
        &installation,
        &current_root.join("other/guest/data")
    ));
    assert!(!candidate_layout_matches(
        &id,
        &candidate.join("another-installation"),
        &data
    ));
    assert!(!candidate_layout_matches("nonempty", &installation, &data));
}

#[test]
fn confirmed_publication_and_existing_receipt_join_on_business_message_without_private_fields() {
    let content = content();
    let body = content.legacy_body();
    let original = request(
        CONVERSATION_CONTENT_SEND_ACTION,
        RemoteRequestEffect::Mutation,
        json!({"mutation_id":"7".repeat(32),"content":content,"body_text":body,"secret":"never_export_arguments"}),
    );
    let published = json!({"version":1,"thread":thread(9),"message":{"message":message(9,&body),"content":content}});
    let reply = response(
        CONVERSATION_CONTENT_SEND_ACTION,
        json!({"result":published}),
    );
    let evidence = capability_evidence(&original, &reply, false).unwrap();
    let (_, exported) = super::super::capture_records(|| {
        record(evidence, &original.workspace_id, "server_host", None)
    });
    let log: Value = serde_json::from_str(&exported).unwrap();
    let row = &log["records"][0];
    let item = &row["conversation_evidence"];
    assert!(row.get("message_id").is_none());
    assert_eq!(
        item["message"]["business_message_id"],
        format!("{:032x}", 9)
    );
    assert_eq!(item["mutation_id"], "7".repeat(32));
    assert_eq!(item["message"]["thread_sequence"], 9);
    assert_eq!(item["message"]["reply_to_message_id"], "5".repeat(32));
    assert_eq!(
        item["message"]["ordered_parts"],
        json!([
            {"kind":"text"},{"kind":"image","sha256":"b".repeat(64),"byte_length":123},{"kind":"text"}
        ])
    );
    assert_eq!(item["via_original_receipt"], false);
    assert!(!exported.contains("never_export_"));
    assert!(!exported.contains(&"4".repeat(32)));

    let fingerprint = "8".repeat(64);
    let lookup = request(
        CONVERSATION_CONTENT_RECEIPT_ACTION,
        RemoteRequestEffect::ReadOnly,
        json!({"mutation_id":"7".repeat(32),"request_fingerprint":fingerprint}),
    );
    let mut found = response(
        CONVERSATION_CONTENT_RECEIPT_ACTION,
        json!({"receipt":{
        "version":1,"mutation_id":"7".repeat(32),"request_fingerprint":fingerprint,
        "result":published,"expires_at_unix_ms":null}}),
    );
    let received =
        serde_json::to_value(capability_evidence(&lookup, &found, false).unwrap()).unwrap();
    assert_eq!(received["via_original_receipt"], true);
    assert_eq!(received["message"], item["message"]);
    assert!(received.get("request_fingerprint").is_none());
    found.data["receipt"]["request_fingerprint"] = json!("9".repeat(64));
    assert!(capability_evidence(&lookup, &found, false).is_none());
    found.data["receipt"]["request_fingerprint"] = json!(fingerprint);
    found.data["receipt"]["result"] = Value::Null;
    assert!(capability_evidence(&lookup, &found, false).is_none());
    assert!(
        capability_evidence(
            &original,
            &response(CONVERSATION_CONTENT_SEND_ACTION, json!({"accepted":true})),
            false
        )
        .is_none()
    );
}

#[test]
fn plain_tail_and_regular_file_have_distinct_publication_shapes() {
    let text = "never_export_tail_marker";
    let tail = request(
        CONVERSATION_MESSAGE_SEND_ACTION,
        RemoteRequestEffect::Mutation,
        json!({"mutation_id":"7".repeat(32),"body_text":text,"reply_to_message_id":"5".repeat(32)}),
    );
    let mut tail_result = response(
        CONVERSATION_MESSAGE_SEND_ACTION,
        json!({"result":{"thread":thread(3),"message":message(3,text)}}),
    );
    let item =
        serde_json::to_value(capability_evidence(&tail, &tail_result, false).unwrap()).unwrap();
    assert_eq!(item["message"]["ordered_parts"], json!([{"kind":"text"}]));
    assert!(!item.to_string().contains(text));
    tail_result.data["result"]["message"]["body_text"] = json!("unexpected");
    assert!(capability_evidence(&tail, &tail_result, false).is_none());

    let file = request(
        CONVERSATION_FILE_SEND_ACTION,
        RemoteRequestEffect::Mutation,
        json!({"mutation_id":"7".repeat(32)}),
    );
    let file_result = response(
        CONVERSATION_FILE_SEND_ACTION,
        json!({"result":{
        "version":1,"thread":thread(4),"message":message(4,"never_export_file_snapshot"),"files":[{
            "display_name":"never_export_file.txt","file_ref":{"version":1,"file_id":"a".repeat(32),
                "sha256":"c".repeat(64),"byte_length":9,"mime_type":"text/plain"}}]}}),
    );
    let item =
        serde_json::to_value(capability_evidence(&file, &file_result, false).unwrap()).unwrap();
    assert_eq!(
        item["message"]["ordered_parts"],
        json!([{"kind":"file","sha256":"c".repeat(64),"byte_length":9}])
    );
    assert!(!item.to_string().contains("never_export_"));
}

#[test]
fn history_is_the_bounded_returned_suffix_and_only_joins_segment_observations_by_original_id() {
    let action = CONVERSATION_CONTENT_MESSAGES_ACTION;
    let content = content();
    let body = content.legacy_body();
    let rows: Vec<_> = (1..=12u64)
        .map(|seq| {
            let mut msg = message(seq, &body);
            if seq == 12 {
                msg["author_role_id"] = json!("framework");
            }
            json!({"message":msg,"content":content})
        })
        .collect();
    let request = request(
        action,
        RemoteRequestEffect::ReadOnly,
        json!({"thread_id":"3".repeat(32)}),
    );
    let valid_id = format!("{:032x}", 12);
    let wrong_id = format!("{:032x}", 11);
    let result = response(
        action,
        json!({"content_message_page":{
        "version":1,"thread_id":"3".repeat(32),"messages":rows,"next_before_thread_sequence":1},
        "message_parts":{
            (valid_id):{"response_id":"never_export_response_id","response_ordinal":1,"response_segment_count":3,
                "response_delivery_status":"publication_uncertain","response_error_code":"never_export_failure"},
            (wrong_id):{"response_id":"never_export_wrong_response","response_ordinal":0,"response_segment_count":1}
        }}),
    );
    let item =
        serde_json::to_value(capability_evidence(&request, &result, false).unwrap()).unwrap();
    assert_eq!(item["page_message_count"], 12);
    let rows = item["messages"].as_array().unwrap();
    assert_eq!(rows.len(), MAX_HISTORY_ROWS);
    assert_eq!(rows[0]["thread_sequence"], 5);
    assert!(rows[6].get("framework_segment").is_none());
    assert_eq!(rows.last().unwrap()["framework_segment"]["ordinal"], 1);
    assert_eq!(
        rows.last().unwrap()["framework_segment"]["status"],
        "publication_uncertain"
    );
    assert!(!item.to_string().contains("never_export_"));
}

#[test]
fn confirmed_receiver_projection_keeps_only_the_matching_business_message_and_attachment() {
    let binding = ConversationMediaTransferBindingV1::Download {
        binding: yichen_contracts::ConversationMediaDownloadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Server {
                server_id: "1".repeat(32),
                workspace_id: "2".repeat(32),
            },
            conversation_id: "3".repeat(32),
            message_id: "5".repeat(32),
            media_ref: serde_json::from_value(media()).unwrap(),
        },
    };
    let mut receipt: TransferCommitReceipt = serde_json::from_value(json!({
        "identity":{"protocol_version":1,"source_id":"2".repeat(32),"transfer_id":"never_export_transfer_id","idempotency_key":"never_export_transfer_key"},
        "status":"committed","object":{"domain":"conversation.media","object_id":"never_export_object","version":"b".repeat(64),"binding_generation":1},
        "storage_owner":"never_export_storage_owner","actor":{"kind":"server_member","member_id":"4".repeat(32),"device_id":"never_export_device"},
        "size_bytes":123,"sha256":"b".repeat(64),"receipt_id":"never_export_receipt_id"
    })).unwrap();
    let item = serde_json::to_value(receiver_confirmation(&binding, &receipt).unwrap()).unwrap();
    assert_eq!(item["business_message_id"], "5".repeat(32));
    assert_eq!(
        item["attachment"],
        json!({"kind":"image","sha256":"b".repeat(64),"byte_length":123})
    );
    assert!(!item.to_string().contains("never_export_"));
    receipt.size_bytes = 124;
    assert!(receiver_confirmation(&binding, &receipt).is_none());
    receipt.size_bytes = 123;
    receipt.sha256 = "c".repeat(64);
    assert!(receiver_confirmation(&binding, &receipt).is_none());
}

#[test]
fn persisted_wire_evidence_cannot_be_exported_in_a_normal_launch_or_with_unchecked_fields() {
    use super::super::{Record, load, persist};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("connection-debug-v1.jsonl");
    let evidence = Evidence::ReceiverConfirmed {
        business_message_id: "4".repeat(32),
        thread_digest: "2".repeat(64),
        receipt_digest: "3".repeat(64),
        attachment: Part::File {
            sha256: "a".repeat(64),
            byte_length: 0,
        },
    };
    let record = Record {
        stage: STAGE.into(),
        conversation_evidence: Some(evidence),
        ..Record::default()
    };
    persist(&path, &std::collections::VecDeque::from([record.clone()])).unwrap();
    assert_eq!(load(&path, true).len(), 1);
    assert!(load(&path, false).is_empty());
    let mut empty = record.clone();
    empty.conversation_evidence = None;
    persist(&path, &std::collections::VecDeque::from([empty])).unwrap();
    assert!(load(&path, true).is_empty());
    assert!(load(&path, false).is_empty());

    let mut injected = serde_json::to_value(record).unwrap();
    injected["conversation_evidence"]["receipt_digest"] = json!("never_export_receipt");
    std::fs::write(&path, serde_json::to_vec(&injected).unwrap()).unwrap();
    assert!(load(&path, true).is_empty());
}
