use super::*;
use serde_json::{Value, json};
use yichen_mod_store::{RuntimePackageMaterial, RuntimeRequestedFeature};

fn material(summary: Value) -> RuntimeReviewMaterial {
    RuntimeReviewMaterial {
        review_id: "review.original".to_owned(),
        task_ref: "external.original".to_owned(),
        execution_ref: "task.original".to_owned(),
        report_ref: "report.original".to_owned(),
        original_request: json!({}),
        original_task: json!({"result_summary":"not the report"}),
        original_report: json!({"result_summary":summary,"artifacts":[{"artifact_ref":"descriptor-only"}]}),
        collected_at_unix_ms: 1,
    }
}

#[test]
fn activation_key_is_fixed_per_original_confirmation_even_after_unknown_outcomes() {
    let original = activation_id_for_confirmation("component-confirm:original").unwrap();
    assert!(original.starts_with("component-activation:"));
    assert!(valid_ref(&original, 256));
    for _ in [
        "first call",
        "outcome unknown",
        "view reopened",
        "explicit same-ID readback",
    ] {
        assert_eq!(
            activation_id_for_confirmation("component-confirm:original").unwrap(),
            original
        );
    }
    assert_ne!(
        activation_id_for_confirmation("component-confirm:other").unwrap(),
        original
    );
    for invalid in ["", "../confirmation", " confirmation"] {
        assert!(activation_id_for_confirmation(invalid).is_err());
    }
}

#[test]
fn strict_v1_payloads_accept_no_external_paths_bytes_scopes_or_new_activation_keys() {
    let valid = [
        json!({"contract_version":1,"import_request_ref":"import.original"}),
        json!({"contract_version":1,"pending_id":"pending.original","limit":20,"after":null}),
        json!({"contract_version":1,"pending_id":"pending.original","review_id":"review.original","after_confirmation":null}),
        json!({"contract_version":1,"confirmation_request_ref":"confirm.original","pending_id":"pending.original","review_id":"review.original","approved_features":[]}),
        json!({"contract_version":1,"confirmation_id":"component-confirm:original"}),
    ];
    let parse = |index, value: Value| match index {
        0 => serde_json::from_value::<ModStoreImportZipCommand>(value).is_ok(),
        1 => serde_json::from_value::<ModStoreSavedReviewsCommand>(value).is_ok(),
        2 => serde_json::from_value::<ModStoreReviewMaterialCommand>(value).is_ok(),
        3 => serde_json::from_value::<ModStoreConfirmLocalCommand>(value).is_ok(),
        4 => serde_json::from_value::<ModStoreActivateConfirmedCommand>(value).is_ok(),
        _ => unreachable!(),
    };
    for (index, payload) in valid.into_iter().enumerate() {
        assert!(parse(index, payload.clone()));
        for field in [
            "path",
            "zip_bytes",
            "scope",
            "store",
            "activation_id",
            "review_evidence",
        ] {
            let mut forged = payload.clone();
            forged[field] = json!("forged");
            assert!(
                !parse(index, forged),
                "payload {index} unexpectedly accepted {field}"
            );
        }
    }
}

#[test]
fn human_text_is_only_the_original_terminal_summary_not_invented_artifact_contents() {
    let text = "Original review summary\nExact source references.";
    assert_eq!(
        original_result_summary(&material(json!(text))).as_deref(),
        Some(text)
    );
    for missing in [Value::Null, json!("   "), json!(123)] {
        assert!(original_result_summary(&material(missing)).is_none());
    }
    let mut missing = material(Value::Null);
    missing
        .original_report
        .as_object_mut()
        .unwrap()
        .remove("result_summary");
    assert!(original_result_summary(&missing).is_none());
}

#[test]
fn permissions_preview_comes_from_frozen_native_package_not_the_review_summary() {
    let requested = vec![RuntimeRequestedFeature {
        feature: RuntimeFeature {
            package_id: "tool.original".to_owned(),
            feature_slice: "read".to_owned(),
        },
        required: true,
    }];
    let frozen = RuntimePendingSnapshot {
        pending_id: "pending.original".to_owned(),
        owner: RuntimeOwnerIdentity {
            person_id: "person.original".to_owned(),
            workspace_id: "workspace.original".to_owned(),
        },
        material: RuntimePackageMaterial {
            package_id: "package.original".to_owned(),
            component_id: "user.original".to_owned(),
            component_version: "1.0.0".to_owned(),
            provider_id: "provider.original".to_owned(),
            version_digest: "a".repeat(64),
            members: vec![],
            requested_features: requested.clone(),
        },
        zip_sha256: "b".repeat(64),
        zip_bytes: Arc::from([]),
    };
    let projected = preview(&frozen).unwrap();
    assert_eq!(projected.requested_features, requested);
    assert_eq!(
        projected.permissions_digest,
        frozen.material.permissions_digest().unwrap()
    );
    assert_eq!(
        serde_json::to_value(ModStoreImportZipResult {
            cancelled: true,
            preview: None
        })
        .unwrap(),
        json!({"cancelled":true,"preview":null})
    );
}

#[test]
fn production_installation_uses_native_main_scope_original_store_and_existing_ports() {
    let source = include_str!("mod_store_installation_commands.rs");
    assert_eq!(source.matches(".mod_store_for_workspace(").count(), 1);
    assert!(source.contains("let captured = CapturedInstallationHost::capture(&app)?;"));
    assert_eq!(source.matches("caller: Webview,").count(), 6);
    assert!(!source.contains("WebviewWindow"));
    assert!(source.contains(
        "validate_request(&request, expected, version, is_main_renderer(&caller))?"
    ));
    assert!(
        source.contains("NativeLocalComponentActivationPort::new(app.clone(), captured.owner())?")
    );
    for required in [
        ".import_zip(",
        ".confirm_local(",
        ".activate_confirmed(",
        ".runtime_review_material(",
        ".runtime_saved_reviews(",
        ".runtime_saved_confirmations(",
        "material.validate_binding(",
        "original_store",
        "content_kind: \"terminal_result_summary\"",
    ] {
        let flat: String = source
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let expected: String = required
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        assert!(flat.contains(&expected), "missing original port {required}");
    }
    for forbidden in [
        ".mod_store()",
        "TerminalReportAck",
        ".submit(",
        ".task_request(",
        "query_opt(",
        "INSERT INTO",
        "provider.chat",
        "DesktopBeichenState",
        "loop {",
    ] {
        assert!(
            !source.contains(forbidden),
            "unexpected alternate entry {forbidden}"
        );
    }
}
