use super::*;

fn binding() -> PrivateToolBinding {
    PrivateToolBinding {
        package_id: "fixture.domain".to_owned(),
        package_version: 3,
        package_digest: "a".repeat(64),
        handler_ref: "fixture.update".to_owned(),
        host_operation: "llm.workbench.tool_packages.call".to_owned(),
        max_result_bytes: 65536,
    }
}

fn call() -> Value {
    json!({
        "loan_id": "loan.fixture", "request_id": "request.fixture", "authority_token": "token.native",
        "caller": {"owner_person_id": "owner.fixture", "workspace_id": "workspace.fixture",
            "caller_kind": "component", "caller_id": "fixture.component", "instance_id": "instance.fixture"},
        "declaration": {"task_port_ref": "port.fixture", "caller_idempotency_key": "submission.fixture",
            "declaration_sha256": "b".repeat(64), "bindings": [binding()]},
        "root": {"parent_request_id": "parent.fixture", "root_execution_id": "root.fixture",
            "public_execution_ref": "execution.fixture", "external_task_ref": null},
        "request": {"schema_version": "1.0", "operation": "execute", "package_id": "fixture.domain",
            "package_version": 3, "package_digest": "a".repeat(64), "handler_ref": "fixture.update",
            "host_operation": "llm.workbench.tool_packages.call", "attempt_ref": "attempt.fixture",
            "idempotency_key": "idempotency.fixture", "effect_receipt_ref": null,
            "current_owner_epoch": "epoch.original", "arguments": {"target": "document.fixture", "revision": 4},
            "execution_id": "child.fixture", "generation": 7, "step_id": "step.fixture",
            "controller_request_sha256": "c".repeat(64), "timeout_ms": 1000, "request_sha256": "d".repeat(64)}
    })
}

fn reviewed() -> PrivateToolMeasurementBoundary {
    PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 {
        binding: binding(),
        review_ref: "review:fixture.local-user-data.v1".to_owned(),
    }
}

fn outcome(disposition: &str) -> PrivateToolDomainOutcome {
    PrivateToolDomainOutcome {
        status: "succeeded".to_owned(),
        disposition: disposition.to_owned(),
        retryable: false,
        retry_after_unix_ms: None,
        result: json!({"disposition": disposition, "business_ref": "document.fixture"}),
        error: None,
    }
}

fn started() -> (PrivateToolMeasurements, Value) {
    let recorder = PrivateToolMeasurements::default();
    let call = call();
    assert_eq!(
        recorder.begin_verified(&call, reviewed()),
        Ok(json!({"state": "started"}))
    );
    (recorder, call)
}

fn host_result(receipt: &PrivateToolMeasurementReceipt) -> Value {
    let mut result = serde_json::to_value(&receipt.domain)
        .unwrap()
        .as_object()
        .unwrap()
        .clone();
    result.extend(receipt.host.as_object().unwrap().clone());
    Value::Object(result)
}

#[test]
fn io_completion_fact_does_not_treat_an_unknown_snapshot_as_finished_work() {
    let recorder = PrivateToolMeasurements::default();
    let call = call();
    assert!(!recorder.completion_io_settled(&call).unwrap());
    recorder.begin_verified(&call, reviewed()).unwrap();
    assert!(!recorder.completion_io_settled(&call).unwrap());
    let token = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "state/result.json",
            4,
        )
        .unwrap();
    let mut domain = outcome("applied");
    domain.status = "outcome_unknown".to_owned();
    let receipt = recorder.complete_verified(&call, domain).unwrap();
    assert_eq!(receipt.host["outcome_known"], false);
    assert!(!recorder.completion_io_settled(&call).unwrap());
    recorder
        .finish_io(token, PrivateToolIoOutcome::OutcomeUnknown)
        .unwrap();
    assert!(
        recorder.completion_io_settled(&call).unwrap(),
        "an effect can remain unknown after actual IO returned"
    );
    let mut forged = call.clone();
    forged["authority_token"] = json!("other-token");
    assert!(recorder.completion_io_settled(&forged).is_err());
}

#[test]
fn native_data_and_commits_have_actual_logical_byte_counts() {
    let (recorder, call) = started();
    let read = b"original source";
    let replacement = b"replacement document";
    let entries = json!({"entries": [{"name": "source.json", "kind": "file"}]});
    let read_token = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::Read,
            "data.fixture",
            "documents/source.json",
            0,
        )
        .unwrap();
    recorder
        .finish_io(
            read_token,
            PrivateToolIoOutcome::Read {
                bytes: read.len() as u64,
            },
        )
        .unwrap();
    let list_token = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::List,
            "data.fixture",
            "documents",
            0,
        )
        .unwrap();
    recorder
        .finish_io(
            list_token,
            PrivateToolIoOutcome::Listed {
                encoded_bytes: encoded_len(&entries).unwrap(),
            },
        )
        .unwrap();
    let write_token = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "documents/result.json",
            replacement.len() as u64,
        )
        .unwrap();
    recorder
        .finish_io(
            write_token.clone(),
            PrivateToolIoOutcome::Committed {
                bytes: replacement.len() as u64,
            },
        )
        .unwrap();
    recorder
        .finish_io(
            write_token,
            PrivateToolIoOutcome::Committed {
                bytes: replacement.len() as u64,
            },
        )
        .unwrap();
    let domain = outcome("applied");
    let receipt = recorder.complete_verified(&call, domain.clone()).unwrap();
    let usage = &receipt.host["cumulative_usage"];
    assert_eq!(usage["database_write_bytes"]["value"], replacement.len());
    assert_eq!(
        usage["step_working_set_bytes"]["value"],
        encoded_len(&call["request"]["arguments"]).unwrap()
            + read.len() as u64
            + encoded_len(&entries).unwrap()
            + replacement.len() as u64
            + encoded_len(&domain.result).unwrap()
    );
    assert_eq!(usage["tool_cost_units"]["value"], 1);
    assert_eq!(receipt.host["effect"], true);
    for dimension in [
        "artifact_bytes",
        "model_projection_bytes",
        "ui_projection_bytes",
        "page_reads",
        "main_lease_ms",
    ] {
        assert_eq!(usage[dimension], json!({"state": "known", "value": 0}));
    }
    assert_eq!(receipt.domain, domain);
    assert!(receipt.host.get("canonical_artifact_commits").is_none());
}

#[test]
fn genuine_no_effect_preserves_disposition_and_does_not_refund_real_tool_time() {
    let (recorder, call) = started();
    recorder
        .inner
        .lock()
        .unwrap()
        .attempts
        .get_mut(&call_key(&call).unwrap())
        .unwrap()
        .started = Instant::now() - std::time::Duration::from_millis(3);
    let mut domain = outcome("validation_failed");
    domain.result = json!({"accepted": false, "disposition": "validation_failed", "issues": [{"code": "invalid_revision"}]});
    let receipt = recorder.complete_verified(&call, domain.clone()).unwrap();
    assert_eq!(receipt.host["executed"], true);
    assert_eq!(receipt.host["effect"], false);
    assert!(
        receipt.host["cumulative_usage"]["wall_time_ms"]["value"]
            .as_u64()
            .unwrap()
            >= 3
    );
    assert_eq!(
        receipt.host["cumulative_usage"]["tool_cost_units"]["value"],
        1
    );
    assert_eq!(host_result(&receipt)["result"], domain.result);
    assert_eq!(host_result(&receipt)["disposition"], "validation_failed");
}

#[test]
fn zero_length_publication_is_still_an_effect_and_cannot_claim_correctable_no_effect() {
    let (recorder, call) = started();
    let write = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "empty.txt",
            0,
        )
        .unwrap();
    recorder
        .finish_io(write, PrivateToolIoOutcome::Committed { bytes: 0 })
        .unwrap();
    let uncertain = recorder
        .complete_verified(&call, outcome("validation_failed"))
        .unwrap();
    assert_eq!(uncertain.host["status"], "outcome_unknown");
    assert_eq!(uncertain.host["executed"], Value::Null);
    assert_eq!(uncertain.host["effect"], Value::Null);
    assert_eq!(
        uncertain.host["responsibility_receipt_ref"],
        uncertain.host["receipt_ref"]
    );
    assert_eq!(
        uncertain.host["cumulative_usage"]["database_write_bytes"]["value"],
        0
    );
    let actual = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    assert_eq!(actual.host["effect"], true);
    assert_eq!(actual.host["status"], "succeeded");
    assert_eq!(actual.host["receipt_ref"], uncertain.host["receipt_ref"]);
}

#[test]
fn rejected_domain_with_validation_details_keeps_actual_committed_effect() {
    let (recorder, call) = started();
    let bytes = b"actually observed caller-state publication";
    let write = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "state/head-0.json",
            bytes.len() as u64,
        )
        .unwrap();
    recorder
        .finish_io(
            write,
            PrivateToolIoOutcome::Committed {
                bytes: bytes.len() as u64,
            },
        )
        .unwrap();
    let mut domain = outcome("rejected");
    domain.status = "failed".to_owned();
    domain.result = json!({"disposition":"validation_failed", "accepted":false});
    let receipt = recorder.complete_verified(&call, domain).unwrap();
    assert_eq!(receipt.host["status"], "failed");
    assert_eq!(receipt.host["outcome_known"], true);
    assert_eq!(receipt.host["executed"], true);
    assert_eq!(receipt.host["effect"], true);
    assert_eq!(
        receipt.host["cumulative_usage"]["database_write_bytes"]["value"],
        bytes.len()
    );
    assert_eq!(
        receipt.host["cumulative_usage"]["tool_cost_units"]["value"],
        1
    );
    assert_eq!(receipt.domain.disposition, "rejected");
    assert_eq!(receipt.domain.result["disposition"], "validation_failed");
}

#[test]
fn unproven_write_and_unfinished_operation_remain_unknown_not_zero_or_no_effect() {
    let (recorder, call) = started();
    let write = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "target.json",
            12,
        )
        .unwrap();
    let waiting = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    assert_eq!(waiting.host["outcome_known"], false);
    assert_eq!(
        waiting.host["cumulative_usage"]["database_write_bytes"]["state"],
        "unknown"
    );
    recorder
        .finish_io(write, PrivateToolIoOutcome::OutcomeUnknown)
        .unwrap();
    let unknown = recorder.reconcile_verified(&call).unwrap().unwrap();
    assert_eq!(unknown.host["effect"], Value::Null);
    assert_eq!(
        unknown.host["measurement_responsibility_receipt_ref"],
        unknown.host["receipt_ref"]
    );
    assert_eq!(
        unknown,
        recorder
            .complete_verified(&call, outcome("applied"))
            .unwrap()
    );
}

#[test]
fn finishing_original_in_flight_io_can_reconcile_without_reexecuting_or_double_counting() {
    let (recorder, call) = started();
    let bytes = b"committed once";
    let write = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "target.json",
            bytes.len() as u64,
        )
        .unwrap();
    let prior = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    assert_eq!(prior.host["outcome_known"], false);
    recorder
        .finish_io(
            write,
            PrivateToolIoOutcome::Committed {
                bytes: bytes.len() as u64,
            },
        )
        .unwrap();
    let final_receipt = recorder.reconcile_verified(&call).unwrap().unwrap();
    assert_eq!(final_receipt.host["outcome_known"], true);
    assert_eq!(
        final_receipt.host["cumulative_usage"]["database_write_bytes"]["value"],
        bytes.len()
    );
    assert_eq!(
        final_receipt,
        recorder.reconcile_verified(&call).unwrap().unwrap()
    );
    assert_eq!(
        final_receipt,
        recorder
            .complete_verified(&call, outcome("applied"))
            .unwrap()
    );
    assert_eq!(
        recorder.begin_verified(&call, reviewed()).unwrap(),
        json!({"state": "completed", "receipt": final_receipt})
    );
    assert!(
        recorder
            .begin_io(
                &call,
                PrivateToolIoKind::Read,
                "data.fixture",
                "target.json",
                0
            )
            .is_err()
    );
}

#[test]
fn full_call_identity_includes_epoch_scope_root_arguments_version_and_timeout() {
    let (recorder, call) = started();
    for pointer in [
        "/caller/owner_person_id",
        "/root/root_execution_id",
        "/request/current_owner_epoch",
        "/request/package_digest",
        "/request/arguments/target",
        "/request/request_sha256",
        "/request/controller_request_sha256",
        "/request/step_id",
    ] {
        let mut other = call.clone();
        *other.pointer_mut(pointer).unwrap() = json!("different");
        assert_eq!(
            recorder.complete_verified(&other, outcome("applied")),
            Err(CONFLICT),
            "{pointer}"
        );
    }
    for pointer in [
        "/request/generation",
        "/request/package_version",
        "/request/timeout_ms",
    ] {
        let mut other = call.clone();
        *other.pointer_mut(pointer).unwrap() = json!(99);
        assert_eq!(
            recorder.reconcile_verified(&other),
            Err(CONFLICT),
            "{pointer}"
        );
    }
    let mut incompatible = reviewed();
    if let PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 { binding, .. } =
        &mut incompatible
    {
        binding.package_version += 1;
    }
    assert_eq!(
        PrivateToolMeasurements::default().begin_verified(&call, incompatible),
        Err(CONFLICT)
    );
}

#[test]
fn duplicate_attempt_or_complete_ack_loss_never_starts_a_second_effect_or_clock() {
    let (recorder, call) = started();
    assert_eq!(
        recorder.begin_verified(&call, reviewed()),
        Ok(json!({"state": "pending"}))
    );
    let first = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    let second = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(
        first.host["completed_at_unix_ms"],
        second.host["completed_at_unix_ms"]
    );
    assert_eq!(
        recorder.complete_verified(&call, outcome("replayed")),
        Err(CONFLICT)
    );
}

#[test]
fn cancellation_after_a_known_commit_retains_the_effect_and_original_attempt() {
    let (recorder, call) = started();
    let write = recorder
        .begin_io(
            &call,
            PrivateToolIoKind::AtomicReplace,
            "data.fixture",
            "target.json",
            1,
        )
        .unwrap();
    recorder
        .finish_io(write, PrivateToolIoOutcome::Committed { bytes: 1 })
        .unwrap();
    let mut domain = outcome("cancelled");
    domain.status = "cancelled".to_owned();
    let receipt = recorder.complete_verified(&call, domain).unwrap();
    assert_eq!(receipt.host["status"], "cancelled");
    assert_eq!(receipt.host["effect"], true);
    assert_eq!(receipt.host["attempt_ref"], call["request"]["attempt_ref"]);
}

#[test]
fn arbitrary_extensions_do_not_gain_reviewed_zero_measurements_or_effect_proof() {
    let recorder = PrivateToolMeasurements::default();
    let call = call();
    recorder
        .begin_verified(&call, PrivateToolMeasurementBoundary::UnobservedExtensions)
        .unwrap();
    let receipt = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    assert_eq!(receipt.host["outcome_known"], false);
    assert_eq!(receipt.host["effect"], Value::Null);
    for dimension in FRAMEWORK_DIMENSIONS {
        assert_eq!(
            receipt.host["cumulative_usage"][dimension]["state"],
            "unknown"
        );
    }
    let source = &receipt.host["measurement_provenance"][0];
    assert_eq!(
        source["method_ref"],
        "private-tools.native-observed-io.partial.v1"
    );
    assert_eq!(source["authority_ref"], AUTHORITY);
    assert_eq!(source["source_kind"], "package_host_receipt");
}

#[test]
fn source_provenance_uses_existing_sorted_json_digest_and_domains_cannot_supply_measurements() {
    let (recorder, call) = started();
    let receipt = recorder
        .complete_verified(&call, outcome("applied"))
        .unwrap();
    let source = receipt.host["measurement_provenance"][0].clone();
    let mut unsigned = source.as_object().unwrap().clone();
    unsigned.remove("provenance_sha256");
    assert_eq!(
        source["provenance_sha256"],
        digest(&Value::Object(unsigned)).unwrap()
    );
    let mut forged = serde_json::to_value(outcome("applied")).unwrap();
    forged["cumulative_usage"] = json!({});
    assert!(serde_json::from_value::<PrivateToolDomainOutcome>(forged).is_err());
    let mut projected = outcome("applied");
    projected.result = json!({"workbench_canonical_artifacts": []});
    assert_eq!(projected.validate(), Err(INVALID));
}

#[test]
fn process_local_journal_absence_is_not_a_durable_no_execution_or_commit_receipt() {
    let fresh_process = PrivateToolMeasurements::default();
    assert_eq!(fresh_process.reconcile_verified(&call()), Ok(None));
    assert_eq!(
        fresh_process.complete_verified(&call(), outcome("applied")),
        Err(ABSENT)
    );
    assert!(
        fresh_process
            .begin_io(
                &call(),
                PrivateToolIoKind::Read,
                "data.fixture",
                "target.json",
                0
            )
            .is_err()
    );
}
