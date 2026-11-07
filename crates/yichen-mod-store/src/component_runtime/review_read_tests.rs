use super::*;
use crate::component_runtime::tests::{evidence, feature, material};
use serde_json::json;

fn fixture() -> (FrozenRuntimeMetadata, RuntimeReviewEvidence) {
    let (package, _) = material("1.0.0", b"original");
    let frozen = FrozenRuntimeMetadata {
        material: package,
        zip_sha256: sha256_hex(b"zip"),
    };
    let mut original = evidence("review.original");
    original.material.original_request["business_input"] = json!({"package_review":{
        "pending_id":"pending.original","zip_sha256":frozen.zip_sha256,
        "version_digest":frozen.material.version_digest,
        "permissions_digest":frozen.material.permissions_digest().unwrap()
    }});
    (frozen, original)
}

fn summary(
    frozen: &FrozenRuntimeMetadata,
    original: &RuntimeReviewEvidence,
    ack: Option<&RuntimeReviewEvidence>,
) -> Result<RuntimeSavedReviewSummary, ModStoreError> {
    let material = serde_json::to_string(&original.material).unwrap();
    let evidence = ack.map(|value| serde_json::to_string(value).unwrap());
    let digest = evidence.as_ref().map(|value| sha256_hex(value.as_bytes()));
    read_summary(
        frozen,
        "pending.original",
        &original.material.review_id,
        original.material.collected_at_unix_ms,
        &material,
        &sha256_hex(material.as_bytes()),
        evidence.as_deref().zip(digest.as_deref()),
    )
}

#[test]
fn saved_material_is_not_a_persisted_ack_or_installation_receipt() {
    let (frozen, original) = fixture();
    assert!(
        !summary(&frozen, &original, None)
            .unwrap()
            .accepted_ack_stored
    );
    assert!(
        summary(&frozen, &original, Some(&original))
            .unwrap()
            .accepted_ack_stored
    );
    let material_only = serde_json::to_value(summary(&frozen, &original, None).unwrap()).unwrap();
    assert_eq!(material_only["accepted_ack_stored"], false);
    assert!(material_only.get("installable").is_none());
    assert!(material_only.get("confirmed").is_none());
}

#[test]
fn ack_projection_rejects_missing_ack_changed_material_and_bad_digests() {
    let (frozen, original) = fixture();
    for mutation in 0..4 {
        let mut changed = original.clone();
        match mutation {
            0 => changed.acknowledgement_response["acknowledged"] = json!(false),
            1 => {
                changed.material.original_report["result_summary"] = json!("different saved report")
            }
            2 => changed.acknowledgement_request["report_ref"] = json!("report.other"),
            3 => changed.acknowledgement_response["error"] = json!({"code":"unknown"}),
            _ => unreachable!(),
        }
        assert!(summary(&frozen, &original, Some(&changed)).is_err());
    }
    let material = serde_json::to_string(&original.material).unwrap();
    assert!(
        read_summary(
            &frozen,
            "pending.original",
            &original.material.review_id,
            8,
            &material,
            &"0".repeat(64),
            None
        )
        .is_err()
    );
    let evidence = serde_json::to_string(&original).unwrap();
    assert!(
        read_summary(
            &frozen,
            "pending.original",
            &original.material.review_id,
            8,
            &material,
            &sha256_hex(material.as_bytes()),
            Some((&evidence, &"0".repeat(64)))
        )
        .is_err()
    );
    assert!(
        read_summary(
            &frozen,
            "pending.other",
            &original.material.review_id,
            8,
            &material,
            &sha256_hex(material.as_bytes()),
            None
        )
        .is_err()
    );
}

#[test]
fn confirmation_and_receipt_projection_require_original_frozen_bindings() {
    let (frozen, original) = fixture();
    let confirmation = RuntimeLocalConfirmation {
        confirmation_id: "confirmation.original".to_owned(),
        review_id: original.material.review_id,
        pending_id: "pending.original".to_owned(),
        zip_sha256: frozen.zip_sha256.clone(),
        version_digest: frozen.material.version_digest.clone(),
        permissions_digest: frozen.material.permissions_digest().unwrap(),
        approved_features: vec![feature("read")],
        confirmed_previous_head: None,
        confirmed_at_unix_ms: 20,
    };
    let json = serde_json::to_string(&confirmation).unwrap();
    let read = |pending, review, id, time, digest: &str| {
        read_confirmation(&frozen, pending, review, id, time, &json, digest)
    };
    assert_eq!(
        read(
            "pending.original",
            &confirmation.review_id,
            &confirmation.confirmation_id,
            20,
            &sha256_hex(json.as_bytes())
        )
        .unwrap(),
        confirmation
    );
    assert!(
        read(
            "pending.other",
            &confirmation.review_id,
            &confirmation.confirmation_id,
            20,
            &sha256_hex(json.as_bytes())
        )
        .is_err()
    );
    assert!(
        read(
            "pending.original",
            "review.other",
            &confirmation.confirmation_id,
            20,
            &sha256_hex(json.as_bytes())
        )
        .is_err()
    );
    assert!(
        read(
            "pending.original",
            &confirmation.review_id,
            &confirmation.confirmation_id,
            21,
            &sha256_hex(json.as_bytes())
        )
        .is_err()
    );
    let receipt = RuntimeActivationReceipt {
        activation_id: "activation.original".to_owned(),
        component_id: frozen.material.component_id.clone(),
        component_version: frozen.material.component_version.clone(),
        version_digest: frozen.material.version_digest.clone(),
        generation: 1,
        confirmation_id: confirmation.confirmation_id.clone(),
        activated_at_unix_ms: 30,
    };
    require_receipt(&frozen, &confirmation, &receipt).unwrap();
    for mutation in 0..5 {
        let mut changed = receipt.clone();
        match mutation {
            0 => changed.confirmation_id.push_str(".other"),
            1 => changed.component_id.push_str(".other"),
            2 => changed.version_digest = "0".repeat(64),
            3 => changed.generation = 0,
            4 => changed.activated_at_unix_ms = 0,
            _ => unreachable!(),
        }
        assert!(require_receipt(&frozen, &confirmation, &changed).is_err());
    }
    let unconfirmed = serde_json::to_value(RuntimeSavedConfirmation {
        confirmation,
        receipt: None,
    })
    .unwrap();
    assert!(unconfirmed["receipt"].is_null());
    assert!(unconfirmed.get("failed").is_none());
}

#[test]
fn discovery_pages_are_bounded_and_cursors_are_exact_original_positions() {
    for limit in [0, RUNTIME_SAVED_REVIEW_MAX_PAGE_SIZE + 1] {
        assert!(validate_page(limit, None).is_err());
    }
    assert!(validate_page(1, None).is_ok());
    assert!(validate_page(20, Some((8, "review.original"))).is_ok());
    for cursor in [
        (0, "review.original"),
        (8, ""),
        (u64::MAX, "review.original"),
    ] {
        assert!(validate_page(20, Some(cursor)).is_err());
    }
    assert!(
        serde_json::from_value::<RuntimeSavedReviewCursor>(json!({
            "collected_at_unix_ms":8,"review_id":"review.original","owner":"other"
        }))
        .is_err()
    );
    assert!(serde_json::from_value::<RuntimeSavedConfirmationCursor>(json!({
        "confirmed_at_unix_ms":20,"confirmation_id":"confirmation.original","activation_id":"forged"
    })).is_err());
}

#[test]
fn read_only_discovery_stays_in_the_original_owner_pending_and_review_domain() {
    assert!(
        SAVED_REVIEWS_SQL
            .contains("m.pending_id=$1 AND m.owner_person_id=$2 AND m.workspace_id=$3")
    );
    assert!(
        SAVED_REVIEWS_SQL
            .contains("ORDER BY m.collected_at_unix_ms DESC,m.review_id DESC LIMIT $6")
    );
    assert!(SAVED_CONFIRMATIONS_SQL.contains("r.pending_id=$1 AND r.review_id=$2"));
    assert!(SAVED_CONFIRMATIONS_SQL.contains("c.owner_person_id=$3 AND c.workspace_id=$4"));
    let source = include_str!("review_read.rs");
    assert_eq!(source.matches(".read_only(true)").count(), 2);
    for forbidden in [
        "INSERT INTO",
        "UPDATE yichen_mod_store",
        "DELETE FROM",
        "CREATE TABLE",
        "TerminalReportAck",
        "confirm_runtime_install(",
    ] {
        assert!(
            !source.contains(forbidden),
            "unexpected write/admission path {forbidden}"
        );
    }
}
