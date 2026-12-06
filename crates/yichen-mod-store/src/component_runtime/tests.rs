use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;

use super::RUNTIME_MIGRATION_SQL;
use super::model::*;
use crate::{ModStoreErrorKind, sha256_hex};

pub(super) fn material(
    version: &str,
    bytes: &[u8],
) -> (RuntimePackageMaterial, BTreeMap<String, Arc<[u8]>>) {
    let members = BTreeMap::from([("author.js".to_owned(), Arc::<[u8]>::from(bytes))]);
    let material = RuntimePackageMaterial {
        package_id: "user.runtime-package".to_owned(),
        component_id: "user.runtime-test".to_owned(),
        component_version: version.to_owned(),
        provider_id: "user.runtime-provider".to_owned(),
        version_digest: sha256_hex(version.as_bytes()),
        members: vec![RuntimeMemberDigest {
            path: "author.js".to_owned(),
            sha256: sha256_hex(bytes),
            size_bytes: bytes.len() as u64,
        }],
        requested_features: vec![
            RuntimeRequestedFeature {
                feature: feature("read"),
                required: true,
            },
            RuntimeRequestedFeature {
                feature: feature("write"),
                required: false,
            },
        ],
    };
    (material, members)
}

pub(super) fn feature(name: &str) -> RuntimeFeature {
    RuntimeFeature {
        package_id: "user.test-tool".to_owned(),
        feature_slice: name.to_owned(),
    }
}

pub(super) fn evidence(review_id: &str) -> RuntimeReviewEvidence {
    let task_ref = format!("external:{review_id}");
    let execution_ref = format!("task:{review_id}");
    let report_ref = format!("report:{review_id}");
    RuntimeReviewEvidence {
        material: RuntimeReviewMaterial {
            review_id: review_id.to_owned(),
            task_ref: task_ref.clone(),
            execution_ref: execution_ref.clone(),
            report_ref: report_ref.clone(),
            collected_at_unix_ms: 8,
            original_request: json!({"schema_version":"2.0","operation":"llm.task.submit",
            "external_task_ref":task_ref,"business_input":{}}),
            original_task: json!({"schema_version":"2.0","operation":"llm.task.get.result","disposition":"found",
            "execution_ref":execution_ref,"error":null,"task":{"execution_ref":execution_ref,
            "lifecycle_state":"terminal","terminal_disposition":"completed","task_port_ref":"port:llm-workbench-module-v2"}}),
            original_report: json!({"schema_version":"terminal-report.v1","execution_ref":execution_ref,
            "report_ref":report_ref,"external_task_ref":task_ref,"task_port_ref":"port:llm-workbench-module-v2",
            "terminal_disposition":"completed","acceptance_coverage_verified":true,
            "required_evidence_committed":true,"structured_self_review_committed":true,"result_summary":"review data"}),
        },
        reviewed_at_unix_ms: 10,
        acknowledgement_request: json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
            "caller_idempotency_key":"ack:original","report_ref":report_ref,"disposition":"accepted","reason":null}),
        acknowledgement_response: json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack.result",
            "caller_idempotency_key":"ack:original","report_ref":report_ref,"disposition":"accepted",
            "acknowledged":true,"acknowledged_at_unix_ms":9,"error":null}),
    }
}

#[test]
fn runtime_grants_are_the_exact_declared_confirmed_intersection() {
    let (material, _) = material("1.0.0", b"code");
    material
        .validate_grants(&[feature("read")])
        .expect("optional is not mandatory");
    material
        .validate_grants(&[feature("read"), feature("write")])
        .expect("explicit optional grant");
    for grants in [
        vec![],
        vec![feature("write")],
        vec![feature("read"), feature("shell")],
        vec![feature("read"), feature("read")],
        vec![feature("write"), feature("read")],
    ] {
        assert_eq!(
            material.validate_grants(&grants).unwrap_err().kind(),
            ModStoreErrorKind::InvalidInput
        );
    }
}

#[test]
fn runtime_material_checks_actual_bytes_and_canonical_members() {
    let (material, members) = material("1.0.0", b"original");
    material.verify_members(&members).expect("exact source");
    let mut changed = members.clone();
    changed.insert("author.js".to_owned(), Arc::from(b"replaced".as_slice()));
    assert!(material.verify_members(&changed).is_err());
    changed.insert("extra.js".to_owned(), Arc::from(b"extra".as_slice()));
    assert!(material.verify_members(&changed).is_err());
    for path in [
        "../outside",
        "C:drive",
        "/absolute",
        "a\\b",
        "a//b",
        "CON.txt",
        "dir/LPT1",
        "a.",
        "a ",
    ] {
        let mut invalid = material.clone();
        invalid.members[0].path = path.to_owned();
        assert!(invalid.validate().is_err(), "{path}");
    }
    let mut alias = material.clone();
    alias.members.push(RuntimeMemberDigest {
        path: "AUTHOR.js".to_owned(),
        sha256: sha256_hex(b"other"),
        size_bytes: 5,
    });
    alias
        .members
        .sort_by(|left, right| left.path.cmp(&right.path));
    assert!(alias.validate().is_err());
}

#[test]
fn runtime_material_has_bounded_members_and_does_not_claim_system_ids() {
    let (original, _) = material("1.0.0", b"code");
    for id in ["yichen.reader", "beichen.hub"] {
        let mut invalid = original.clone();
        invalid.component_id = id.to_owned();
        assert!(invalid.validate().is_err());
    }
    let mut false_first_party = original.clone();
    false_first_party.provider_id = "provider.yichen".to_owned();
    assert!(false_first_party.validate().is_err());
    let mut huge = original.clone();
    huge.members[0].size_bytes = 8 * 1024 * 1024 + 1;
    assert!(huge.validate().is_err());
    let mut total = original;
    total.members = (0..9)
        .map(|index| RuntimeMemberDigest {
            path: format!("{index}.js"),
            sha256: "a".repeat(64),
            size_bytes: 8 * 1024 * 1024,
        })
        .collect();
    assert!(total.validate().is_err());
}

#[test]
fn runtime_review_preserves_and_binds_the_complete_original_ack() {
    let original = evidence("review:one");
    original.validate().expect("original native port records");
    for field in ["caller_idempotency_key", "report_ref", "disposition"] {
        let mut other = original.clone();
        other.acknowledgement_response[field] = json!("other");
        assert!(other.validate().is_err(), "{field}");
    }
    for (field, value) in [
        ("acknowledged", json!(false)),
        ("error", json!({"code":"unknown"})),
    ] {
        let mut other = original.clone();
        other.acknowledgement_response[field] = value;
        assert!(other.validate().is_err(), "{field}");
    }
    let mut missing_reason = original.clone();
    missing_reason
        .acknowledgement_request
        .as_object_mut()
        .unwrap()
        .remove("reason");
    assert!(missing_reason.validate().is_err());
    let mut other_report = original.clone();
    other_report.material.original_report["execution_ref"] = json!("task:other");
    assert!(other_report.validate().is_err());
    let mut not_completed = original;
    not_completed.material.original_report["terminal_disposition"] = json!("blocked");
    assert!(not_completed.validate().is_err());
}

#[test]
fn runtime_confirmation_is_frozen_to_the_reviewed_version_and_permissions() {
    let (material, _) = material("1.0.0", b"code");
    let confirmation = RuntimeLocalConfirmation {
        confirmation_id: "confirm:one".to_owned(),
        review_id: "review:one".to_owned(),
        pending_id: "pending.one".to_owned(),
        zip_sha256: "a".repeat(64),
        version_digest: material.version_digest.clone(),
        permissions_digest: material.permissions_digest().unwrap(),
        approved_features: vec![feature("read")],
        confirmed_previous_head: None,
        confirmed_at_unix_ms: 11,
    };
    confirmation.validate(&material).expect("exact proposal");
    let mut other = confirmation.clone();
    other.version_digest = "b".repeat(64);
    assert!(other.validate(&material).is_err());
    let mut other = confirmation.clone();
    other.permissions_digest = "c".repeat(64);
    assert!(other.validate(&material).is_err());
    let mut other = confirmation;
    other.approved_features.push(feature("shell"));
    assert!(other.validate(&material).is_err());
}

#[test]
fn runtime_confirmation_requires_an_explicit_previous_head_fact() {
    let (material, _) = material("1.0.0", b"code");
    let original = RuntimeLocalConfirmation {
        confirmation_id: "confirm:head".to_owned(),
        review_id: "review:head".to_owned(),
        pending_id: "pending.head".to_owned(),
        zip_sha256: "a".repeat(64),
        version_digest: material.version_digest.clone(),
        permissions_digest: material.permissions_digest().unwrap(),
        approved_features: vec![feature("read")],
        confirmed_previous_head: None,
        confirmed_at_unix_ms: 1,
    };
    let mut encoded = serde_json::to_value(&original).unwrap();
    assert!(
        encoded
            .get("confirmed_previous_head")
            .is_some_and(serde_json::Value::is_null)
    );
    let decoded: RuntimeLocalConfirmation = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(decoded, original);
    encoded
        .as_object_mut()
        .unwrap()
        .remove("confirmed_previous_head");
    assert!(
        serde_json::from_value::<RuntimeLocalConfirmation>(encoded).is_err(),
        "missing old draft field cannot mean initial-install None"
    );
}

#[test]
fn runtime_activation_expectations_bind_source_generation_and_exact_previous_identity() {
    let (material, _) = material("1.0.0", b"code");
    let empty = RuntimeActivationExpectation {
        source_generation: 0,
        previous_head: None,
    };
    empty.validate_for(&material.component_id).unwrap();
    let head = RuntimeActivationHead {
        component_id: material.component_id.clone(),
        component_version: material.component_version.clone(),
        version_digest: material.version_digest,
        generation: 1,
        admission_state: RuntimeAdmissionState::Active,
    };
    let expected = RuntimeActivationExpectation {
        source_generation: 1,
        previous_head: Some(head),
    };
    expected.validate_for(&material.component_id).unwrap();
    assert!(expected.validate_for("user.other").is_err());
    let mut invalid = expected.clone();
    invalid.source_generation = 0;
    assert!(invalid.validate_for(&material.component_id).is_err());
    let mut invalid = expected;
    invalid.previous_head.as_mut().unwrap().generation = 0;
    assert!(invalid.validate_for(&material.component_id).is_err());
}

#[test]
fn runtime_pin_admission_requires_native_session_and_parent_role() {
    let original = RuntimePinAdmission {
        pin_id: "pin:instance".to_owned(),
        component_id: "user.component".to_owned(),
        expected_generation: 1,
        kind: RuntimePinKind::Instance,
        parent_pin_id: None,
        host_session_ref: "host:one".to_owned(),
        session_ref: "host:one".to_owned(),
        admitted_at_unix_ms: 1,
    };
    original.validate().expect("instance native capture");
    let mut missing = original.clone();
    missing.kind = RuntimePinKind::Task;
    assert!(missing.validate().is_err());
    let mut invalid = original.clone();
    invalid.session_ref.clear();
    assert!(invalid.validate().is_err());
    let mut invalid = original;
    invalid.parent_pin_id = Some("pin:other".to_owned());
    assert!(invalid.validate().is_err());
}

#[test]
fn runtime_pin_readback_lifecycles_are_facts_not_default_live_authority() {
    assert_eq!(
        RuntimePinLifecycle::parse("live").unwrap(),
        RuntimePinLifecycle::Live
    );
    assert_eq!(
        RuntimePinLifecycle::parse("finalized").unwrap(),
        RuntimePinLifecycle::Finalized
    );
    assert_eq!(
        RuntimePinLifecycle::parse("abandoned_unknown").unwrap(),
        RuntimePinLifecycle::AbandonedUnknown
    );
    assert_eq!(
        RuntimePinLifecycle::parse("unknown").unwrap_err().kind(),
        ModStoreErrorKind::CorruptRecord
    );
}

#[test]
fn migration_v4_appends_authority_without_trusting_old_install_rows() {
    let set = crate::mod_store_migration_set().expect("full schema");
    assert_eq!(
        set.migrations()
            .iter()
            .take(4)
            .map(|migration| migration.version())
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert!(!RUNTIME_MIGRATION_SQL.contains("ALTER TABLE"));
    assert!(!RUNTIME_MIGRATION_SQL.contains("FROM yichen_mod_store.installed_packages"));
    assert!(RUNTIME_MIGRATION_SQL.contains("abandoned_unknown"));
    assert!(RUNTIME_MIGRATION_SQL.contains("component_runtime_confirmations"));
}
