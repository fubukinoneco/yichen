use super::*;

fn typed_fixture() -> (PersonalConversationAiPublish, PersonalConversationHostBinding, Value) {
    parse_typed_fixture(include_str!(
        "../tests/fixtures/pdi_python_public_output_v1.json"
    ))
}

fn android_prepared_fixture() -> (PersonalConversationAiPublish, PersonalConversationHostBinding, Value) {
    parse_typed_fixture(include_str!(
        "../tests/fixtures/pdi_android_prepared_public_output_v2.json"
    ))
}

fn parse_typed_fixture(source: &str) -> (PersonalConversationAiPublish, PersonalConversationHostBinding, Value) {
    let fixture: Value = serde_json::from_str(source).expect("original owner typed golden");
    let request = serde_json::from_value(fixture["publication"].clone()).unwrap();
    let host = PersonalConversationHostBinding::from_native_profile(
        fixture["host"]["person_id"].as_str().unwrap().into(),
        fixture["host"]["device_id"].as_str().unwrap().into(),
        fixture["host"]["workspace_id"].as_str().unwrap().into(),
        "synthetic_database".into(),
    ).unwrap();
    (request, host, fixture)
}

#[test]
fn original_python_typed_public_output_v1_preserves_canonical_hash_and_validates() {
    let (request, host, fixture) = typed_fixture();
    assert_eq!(canonical_fingerprint(&request.output).unwrap(), request.output_sha256);
    for pointer in ["/schema_version", "/target/schema_version", "/payload_parts/0/schema_version"] {
        assert_eq!(request.output.pointer(pointer), Some(&json!("1.0")));
    }
    assert_eq!(validate_public_output(&request, &host, fixture["event_account"].as_str().unwrap(),
        fixture["conversation_kind"].as_str().unwrap()).unwrap(),
        vec![fixture["expected_text"].as_str().unwrap().to_owned()]);
}

#[test]
fn committed_live_projection_excludes_system_hint_error_and_empty_without_changing_output() {
    for (original,host,fixture) in [typed_fixture(),android_prepared_fixture()] {
        let account=fixture["event_account"].as_str().unwrap();
        let kind=fixture["conversation_kind"].as_str().unwrap();
        let accepted=validate_public_output_for_scope_with_live(&original,&host.source_workspace_id,"personal",account,kind).unwrap();
        assert!(accepted.iter().all(|(_,live)|*live));
        for (field,value) in [("hint",json!("system_hint")),("error",json!("error"))] {
            let mut changed=original.clone();
            if field=="hint" {changed.output["payload_parts"][0]["part_type"]=value;}
            else {changed.output["metadata"]["response_kind"]=value;}
            changed.output_sha256=canonical_fingerprint(&changed.output).unwrap();
            let before=changed.output.clone();
            assert!(validate_public_output_for_scope_with_live(&changed,&host.source_workspace_id,"personal",account,kind)
                .unwrap().iter().all(|(_,live)|!*live));
            assert_eq!(changed.output,before);
        }
        let mut empty=original;empty.output["payload_parts"][0]["content"]=json!(" ");
        empty.output_sha256=canonical_fingerprint(&empty.output).unwrap();
        assert!(validate_public_output_for_scope_with_live(&empty,&host.source_workspace_id,"personal",account,kind).is_err());
    }
}

#[test]
fn original_android_bridge_prepared_public_output_v2_preserves_hash_and_validates() {
    let (request, host, fixture) = android_prepared_fixture();
    assert_eq!(canonical_fingerprint(&request.output).unwrap(), request.output_sha256);
    for pointer in ["/schema_version", "/target/schema_version", "/payload_parts/0/schema_version"] {
        assert_eq!(request.output.pointer(pointer), Some(&json!("1.0")));
    }
    assert_eq!(validate_public_output(&request, &host, fixture["event_account"].as_str().unwrap(),
        fixture["conversation_kind"].as_str().unwrap()).unwrap(),
        vec![fixture["expected_text"].as_str().unwrap().to_owned()]);
}

#[test]
fn internal_runtime_adapter_is_not_a_public_connector_even_with_a_valid_hash() {
    for (original, host, fixture) in [typed_fixture(), android_prepared_fixture()] {
        for connector in ["yichen_framework", "another.connector"] {
            let mut request = original.clone();
            request.output["connector_id"] = json!(connector);
            request.output_sha256 = canonical_fingerprint(&request.output).unwrap();
            assert_ne!(request.output_sha256, original.output_sha256);
            assert_eq!(
                validate_public_output(&request, &host, fixture["event_account"].as_str().unwrap(), "direct")
                    .expect_err("An internal or unrelated connector must not enter the public boundary")
                    .kind(),
                ServerConversationErrorKind::InvalidInput,
            );
        }
    }
}

#[test]
fn original_python_typed_public_output_rejects_unsupported_missing_or_private_schema_fields() {
    let (original, host, fixture) = typed_fixture();
    for pointer in ["", "/target", "/payload_parts/0"] {
        for invalid in [json!("2.0"), json!("1.1"), json!(1), Value::Null] {
            let mut request = original.clone();
            request.output.pointer_mut(pointer).unwrap()["schema_version"] = invalid;
            request.output_sha256 = canonical_fingerprint(&request.output).unwrap();
            assert!(validate_public_output(&request, &host, fixture["event_account"].as_str().unwrap(), "direct").is_err(),
                "unsupported schema version accepted at {pointer}");
        }
        let mut missing = original.clone();
        missing.output.pointer_mut(pointer).unwrap().as_object_mut().unwrap().remove("schema_version");
        missing.output_sha256 = canonical_fingerprint(&missing.output).unwrap();
        assert!(validate_public_output(&missing, &host, fixture["event_account"].as_str().unwrap(), "direct").is_err(),
            "missing version accepted at {pointer}");
        let mut private = original.clone();
        private.output.pointer_mut(pointer).unwrap()["private_internal_run"] = json!("must-not-cross-public-boundary");
        private.output_sha256 = canonical_fingerprint(&private.output).unwrap();
        assert!(validate_public_output(&private, &host, fixture["event_account"].as_str().unwrap(), "direct").is_err(),
            "private extra field accepted at {pointer}");
    }
}
