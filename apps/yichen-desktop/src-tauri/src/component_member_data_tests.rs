use super::*;
use serde_json::json;

fn path_request() -> Value {
    json!({
        "contract_version": 1,
        "component_id": "yichen.entry_wordbook",
        "instance_id": "network-instance-1",
        "relative_path": "books/book-1/book.json"
    })
}

#[test]
fn typed_data_requests_cannot_select_an_actor_or_a_host_path() {
    for field in [
        "member_id",
        "host_person_id",
        "person_id",
        "device_id",
        "workspace_id",
        "member_projection",
        "path",
    ] {
        let mut request = path_request();
        request[field] = json!("forged");
        assert!(
            MemberComponentDataOperation::parse(USER_DATA_READ_ACTION, request).is_err(),
            "accepted {field}"
        );
    }
    let mut request = path_request();
    request["contract_version"] = json!(2);
    assert!(matches!(
        MemberComponentDataOperation::parse(USER_DATA_READ_ACTION, request),
        Err("component.member_data_contract_unsupported")
    ));
    assert!(
        MemberComponentDataOperation::parse("component.arbitrary_tool", path_request()).is_err()
    );
}

#[test]
fn typed_actions_declare_the_existing_tool_and_effect_contracts() {
    let read = MemberComponentDataOperation::parse(USER_DATA_READ_ACTION, path_request()).unwrap();
    assert!(!read.is_mutation());
    assert_eq!(read.instance_id(), "network-instance-1");
    assert_eq!(
        read.required_tool(),
        ("yichen.component_user_data", &["user_data.read"][..])
    );
    let delete =
        MemberComponentDataOperation::parse(USER_DATA_DELETE_ACTION, path_request()).unwrap();
    assert!(delete.is_mutation());
    assert_eq!(
        delete.required_tool(),
        ("yichen.component_user_data", &["user_data.delete"][..])
    );
    assert!(MemberComponentDataOperation::is_action(
        USER_DATA_REPLACE_ACTION
    ));
    assert!(!MemberComponentDataOperation::is_action(
        "component.file_save"
    ));
    assert!(
        MemberComponentDataOperation::required_features_for_registered_tool_id(
            yichen_standard_tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID,
        )
        .is_none()
    );
    assert!(
        MemberComponentDataOperation::required_features_for_registered_tool_id(
            "yichen.component_user_data.arbitrary",
        )
        .is_none()
    );
    let mut write_request = path_request();
    write_request["bytes"] = json!([1, 2, 3]);
    for (action, tool_id, features) in [
        (
            USER_DATA_LIST_ACTION,
            COMPONENT_USER_DATA_LIST_TOOL_ID,
            &["user_data.list"][..],
        ),
        (
            USER_DATA_READ_ACTION,
            COMPONENT_USER_DATA_READ_TOOL_ID,
            &["user_data.read"][..],
        ),
        (
            USER_DATA_REPLACE_ACTION,
            COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID,
            &["user_data.atomic_replace"][..],
        ),
        (
            USER_DATA_DELETE_ACTION,
            COMPONENT_USER_DATA_DELETE_TOOL_ID,
            &["user_data.delete"][..],
        ),
    ] {
        let request = if action == USER_DATA_REPLACE_ACTION {
            write_request.clone()
        } else {
            path_request()
        };
        let operation = MemberComponentDataOperation::parse(action, request).unwrap();
        assert_eq!(operation.registered_tool_id(), tool_id);
        assert_eq!(
            operation.required_tool(),
            (COMPONENT_USER_DATA_PACKAGE_ID, features)
        );
        assert_eq!(
            MemberComponentDataOperation::required_features_for_registered_tool_id(tool_id),
            Some(features)
        );
    }
    for (action, tool_id, input, features) in [
        (
            ANNOTATION_LIST_ACTION,
            ANNOTATION_STORE_LIST_TOOL_ID,
            json!({"cursor":null,"limit":20,"include_deleted":false}),
            &["annotation.records"][..],
        ),
        (
            ANNOTATION_UPSERT_ACTION,
            ANNOTATION_STORE_UPSERT_TOOL_ID,
            json!({"mutation_id":"m1","expected_revision":0,"record_id":"r1","record_type":"note","anchor":{"version":1,"kind":"section","index":0},"body":"note"}),
            &["annotation.records", "annotation.cas"][..],
        ),
        (
            ANNOTATION_DELETE_ACTION,
            ANNOTATION_STORE_DELETE_TOOL_ID,
            json!({"mutation_id":"m2","expected_revision":1,"record_id":"r1"}),
            &["annotation.records", "annotation.cas"][..],
        ),
    ] {
        let operation = MemberComponentDataOperation::parse(action, json!({
            "contract_version":1,"component_id":"yichen.reader","instance_id":"network-instance-1",
            "object":{"kind":"reader_document_sha256","sha256":"c".repeat(64)},"input":input,
        })).unwrap();
        assert_eq!(operation.registered_tool_id(), tool_id);
        assert_eq!(
            operation.required_tool(),
            (ANNOTATION_STORE_PACKAGE_ID, features)
        );
        assert_eq!(
            MemberComponentDataOperation::required_features_for_registered_tool_id(tool_id),
            Some(features)
        );
    }
}

#[test]
fn annotation_payload_separates_the_exact_lease_from_persistent_mutation_identity() {
    let input = json!({
        "mutation_id": "mutation-1", "expected_revision": 0, "record_id": "note-1",
        "record_type": "note", "anchor": {"version":1,"kind":"section","index":0}, "body":"first"
    });
    let request = json!({
        "contract_version": 1, "component_id": "yichen.reader", "instance_id": "network-instance-1",
        "object": {"kind":"reader_document_sha256","sha256":"c".repeat(64)}, "input": input
    });
    let MemberComponentDataOperation::AnnotationUpsert(decoded) =
        MemberComponentDataOperation::parse(ANNOTATION_UPSERT_ACTION, request.clone()).unwrap()
    else {
        panic!("annotation upsert");
    };
    let fingerprint = serde_json::to_value(&decoded.input).unwrap();
    assert_eq!(fingerprint, input);
    assert!(fingerprint.get("instance_id").is_none());
    assert!(fingerprint.get("device_id").is_none());

    let mut forged = request.clone();
    forged["object"]["sha256"] = json!("../document");
    assert!(MemberComponentDataOperation::parse(ANNOTATION_UPSERT_ACTION, forged).is_err());
    let mut wrong_component = request.clone();
    wrong_component["component_id"] = json!("yichen.journal");
    assert!(
        MemberComponentDataOperation::parse(ANNOTATION_UPSERT_ACTION, wrong_component).is_err()
    );
    let mut native_selector = request.clone();
    native_selector["member_projection"] =
        json!({"workspace_id":"forged","member_id":"d".repeat(32)});
    assert!(
        MemberComponentDataOperation::parse(ANNOTATION_UPSERT_ACTION, native_selector).is_err()
    );
    let mut forged_input = request;
    forged_input["input"]["instance_id"] = json!("other-device-instance");
    assert!(MemberComponentDataOperation::parse(ANNOTATION_UPSERT_ACTION, forged_input).is_err());
}
