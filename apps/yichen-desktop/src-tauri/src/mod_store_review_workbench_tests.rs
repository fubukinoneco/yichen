use super::*;

const NEGATIVE_RUN: &str = "modstore-review:negative-test";
const NEGATIVE_CALLER: &str = "modstore.review.negative-test";

fn negative_execution() -> String {
    format!("task:{}", "a".repeat(64))
}

fn negative_records() -> ReviewCallRecords {
    ReviewCallRecords {
        submit_attempted: true,
        submit: Some(ModuleTaskDispatchAttempt {
            canonical_request: json!({"schema_version":"2.0","operation":"llm.task.submit",
                "task_port_ref":MODULE_TASK_PORT_REF,"external_task_ref":NEGATIVE_RUN,
                "caller_idempotency_key":NEGATIVE_CALLER}),
            result: Ok(
                json!({"schema_version":"2.0","operation":"llm.task.submit.result",
                "task_port_ref":MODULE_TASK_PORT_REF,"caller_idempotency_key":NEGATIVE_CALLER,
                "disposition":"admitted","admitted":true,"retryable":false,"retry_after_unix_ms":null,
                "execution_ref":negative_execution(),"lifecycle_state":"queued","display":{},"error":null}),
            ),
        }),
        ..ReviewCallRecords::default()
    }
}

fn negative_reply(
    operation: ModuleWorkbenchTaskOperation,
    request: &Value,
    disposition: &str,
) -> Value {
    match operation {
        ModuleWorkbenchTaskOperation::Get => {
            json!({"schema_version":"2.0","operation":"llm.task.get.result",
            "execution_ref":negative_execution(),"disposition":"final","error":null,"task":{
                "execution_ref":negative_execution(),"task_port_ref":MODULE_TASK_PORT_REF,
                "lifecycle_state":"terminal","terminal_disposition":disposition}})
        }
        ModuleWorkbenchTaskOperation::TerminalReportPull => json!({"schema_version":"2.0",
            "operation":"llm.task.terminal-report.pull.result","reports":[{
                "schema_version":"terminal-report.v1","report_ref":format!("terminal-report:{}", "b".repeat(64)),
                "execution_ref":negative_execution(),"external_task_ref":NEGATIVE_RUN,
                "task_port_ref":MODULE_TASK_PORT_REF,"terminal_disposition":disposition,
                "finalized_at_unix_ms":10,"result_summary":"Original unsuccessful review summary."}]}),
        ModuleWorkbenchTaskOperation::TerminalReportAck => json!({"schema_version":"2.0",
            "operation":"llm.task.terminal-report.ack.result",
            "caller_idempotency_key":request["caller_idempotency_key"],"report_ref":request["report_ref"],
            "disposition":request["disposition"],"acknowledged":true,"acknowledged_at_unix_ms":11,"error":null}),
        _ => panic!("negative finish must never submit, list, cancel or restore a Task"),
    }
}

fn negative_attempt(
    operation: ModuleWorkbenchTaskOperation,
    mut request: Value,
    result: Result<Value, &'static str>,
) -> ModuleTaskDispatchAttempt {
    request["schema_version"] = json!("2.0");
    request["operation"] = json!(operation.standard_operation());
    ModuleTaskDispatchAttempt {
        canonical_request: request,
        result,
    }
}

#[test]
fn unsuccessful_terminals_drop_only_the_original_report_and_never_make_success_material() {
    for disposition in ["failed", "blocked", "cancelled"] {
        let mut records = negative_records();
        let mut calls = Vec::new();
        let result = records
            .finish_unsuccessful(
                NEGATIVE_RUN,
                NEGATIVE_CALLER,
                |operation, request| {
                    calls.push(operation);
                    if operation == ModuleWorkbenchTaskOperation::TerminalReportAck {
                        assert_eq!(request["disposition"], "dropped");
                        assert_eq!(request["reason"], UNSUCCESSFUL_DROP_REASON);
                    }
                    let response = negative_reply(operation, &request, disposition);
                    Ok(negative_attempt(operation, request, Ok(response)))
                },
                || Ok(true),
            )
            .unwrap();
        assert_eq!(
            calls,
            vec![
                ModuleWorkbenchTaskOperation::Get,
                ModuleWorkbenchTaskOperation::TerminalReportPull,
                ModuleWorkbenchTaskOperation::TerminalReportAck
            ]
        );
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({
            "finish_disposition":"terminal_report_dropped","terminal_disposition":disposition,
            "released":true,"release_state":"released"})
        );
        assert!(records.material.is_none());
        assert!(records.evidence.is_none());
        assert!(!records.ack_attempted);
    }
}

#[test]
fn completed_active_and_original_success_ack_cannot_enter_unsuccessful_drop() {
    for active in [false, true] {
        let mut records = negative_records();
        let result = records.finish_unsuccessful(
            NEGATIVE_RUN,
            NEGATIVE_CALLER,
            |operation, request| {
                assert_eq!(operation, ModuleWorkbenchTaskOperation::Get);
                let mut response = negative_reply(operation, &request, "completed");
                if active {
                    response["disposition"] = json!("active");
                    response["task"]["lifecycle_state"] = json!("active");
                    response["task"]["terminal_disposition"] = Value::Null;
                }
                Ok(negative_attempt(operation, request, Ok(response)))
            },
            || panic!("active/completed Tasks cannot be released through unsuccessful finish"),
        );
        assert_eq!(
            result.unwrap_err(),
            if active { INCOMPLETE } else { NOT_UNSUCCESSFUL }
        );
        assert!(!records.unsuccessful_ack_attempted);
    }
    let mut records = negative_records();
    records.ack_attempted = true;
    assert_eq!(
        records
            .finish_unsuccessful(
                NEGATIVE_RUN,
                NEGATIVE_CALLER,
                |_, _| panic!("successful ACK intent cannot change to dropped"),
                || panic!("successful ACK intent is not a negative cleanup grant")
            )
            .unwrap_err(),
        NOT_UNSUCCESSFUL
    );
}

#[test]
fn empty_mismatched_or_completed_reports_never_ack_or_release() {
    for mutation in 0..11 {
        let mut records = negative_records();
        let result = records.finish_unsuccessful(
            NEGATIVE_RUN,
            NEGATIVE_CALLER,
            |operation, request| {
                assert_ne!(operation, ModuleWorkbenchTaskOperation::TerminalReportAck);
                let mut response = negative_reply(operation, &request, "failed");
                if operation == ModuleWorkbenchTaskOperation::TerminalReportPull {
                    match mutation {
                        0 => {
                            response["reports"][0]["execution_ref"] =
                                json!(format!("task:{}", "c".repeat(64)))
                        }
                        1 => response["reports"][0]["external_task_ref"] = json!("review.other"),
                        2 => response["reports"][0]["task_port_ref"] = json!("port.other"),
                        3 => response["reports"][0]["terminal_disposition"] = json!("completed"),
                        4 => response["reports"][0]["report_ref"] = json!("report.invalid"),
                        5 => response["reports"] = json!([]),
                        6 => {
                            let extra = response["reports"][0].clone();
                            response["reports"].as_array_mut().unwrap().push(extra);
                        }
                        7 => response["reports"][0]["result_summary"] = Value::Null,
                        8 => response["reports"][0]["finalized_at_unix_ms"] = Value::Null,
                        9 => response["operation"] = json!("wrong.operation"),
                        10 => response["reports"][0]["schema_version"] = json!("wrong.version"),
                        _ => unreachable!(),
                    }
                }
                Ok(negative_attempt(operation, request, Ok(response)))
            },
            || panic!("unverified report is not release proof"),
        );
        assert!(result.is_err(), "mutation {mutation}");
        assert!(!records.unsuccessful_ack_attempted);
        assert!(records.unsuccessful_ack.is_none());
    }
}

#[test]
fn unknown_ack_is_retained_without_resending_get_pull_ack_or_releasing() {
    for outer_error in [false, true] {
        let mut records = negative_records();
        let unknown = "llm.workbench.private_tool.outcome_unknown";
        let result = records.finish_unsuccessful(
            NEGATIVE_RUN,
            NEGATIVE_CALLER,
            |operation, request| {
                if operation == ModuleWorkbenchTaskOperation::TerminalReportAck {
                    return if outer_error {
                        Err(unknown)
                    } else {
                        Ok(negative_attempt(operation, request, Err(unknown)))
                    };
                }
                let response = negative_reply(operation, &request, "failed");
                Ok(negative_attempt(operation, request, Ok(response)))
            },
            || panic!("unknown ACK must not release"),
        );
        assert_eq!(result.unwrap_err(), unknown);
        assert!(records.unsuccessful_ack_attempted);
        assert_eq!(
            records
                .finish_unsuccessful(
                    NEGATIVE_RUN,
                    NEGATIVE_CALLER,
                    |_, _| panic!("a lost ACK response never authorizes a resend"),
                    || panic!("a lost ACK response never proves settlement")
                )
                .unwrap_err(),
            if outer_error {
                SUBMISSION_UNKNOWN
            } else {
                unknown
            }
        );
    }
}

#[test]
fn wrong_ack_correlation_or_negative_ack_never_proves_release() {
    for mutation in 0..8 {
        let mut records = negative_records();
        let result = records.finish_unsuccessful(
            NEGATIVE_RUN,
            NEGATIVE_CALLER,
            |operation, request| {
                let mut response = negative_reply(operation, &request, "failed");
                let mut attempt = negative_attempt(operation, request, Ok(response.clone()));
                if operation == ModuleWorkbenchTaskOperation::TerminalReportAck {
                    match mutation {
                        0 => {
                            response["report_ref"] =
                                json!(format!("terminal-report:{}", "c".repeat(64)))
                        }
                        1 => response["caller_idempotency_key"] = json!("ack.other"),
                        2 => response["disposition"] = json!("accepted"),
                        3 => response["acknowledged"] = json!(false),
                        4 => response["error"] = json!({"code":"unknown"}),
                        5 => response["acknowledged_at_unix_ms"] = Value::Null,
                        6 => response["schema_version"] = json!("wrong.version"),
                        7 => {
                            attempt.canonical_request["reason"] =
                                json!("not the original human action")
                        }
                        _ => unreachable!(),
                    }
                    attempt.result = Ok(response);
                }
                Ok(attempt)
            },
            || panic!("unconfirmed ACK cannot release the original scope"),
        );
        assert!(result.is_err(), "mutation {mutation}");
        assert!(records.unsuccessful_ack_attempted);
    }
}

#[test]
fn scope_release_false_or_unknown_is_not_success_and_explicit_recheck_never_reacks() {
    for release in [Ok(false), Err("llm.workbench.release_unknown")] {
        let mut records = negative_records();
        let result = records
            .finish_unsuccessful(
                NEGATIVE_RUN,
                NEGATIVE_CALLER,
                |operation, request| {
                    let response = negative_reply(operation, &request, "cancelled");
                    Ok(negative_attempt(operation, request, Ok(response)))
                },
                || release,
            )
            .unwrap();
        assert!(!result.released());
        let safe = serde_json::to_value(&result).unwrap();
        if release == Ok(false) {
            assert_eq!(safe["release_state"], "not_released");
            assert!(safe.get("release_error").is_none());
        } else {
            assert_eq!(safe["release_state"], "unconfirmed");
            assert_eq!(safe["release_error"], "unclassified");
        }
        assert!(safe.get("original_loan").is_none());
        let original_ack = records
            .unsuccessful_ack
            .as_ref()
            .unwrap()
            .canonical_request
            .clone();
        let repeated = records
            .finish_unsuccessful(
                NEGATIVE_RUN,
                NEGATIVE_CALLER,
                |_, _| panic!("an explicit release recheck must not repeat Task operations"),
                || Ok(true),
            )
            .unwrap();
        assert!(repeated.released());
        assert_eq!(
            records.unsuccessful_ack.as_ref().unwrap().canonical_request,
            original_ack
        );
    }
}

#[test]
fn only_original_explicit_rejection_can_release_without_execution_pull_or_ack() {
    let mut rejected = negative_records();
    rejected.submit.as_mut().unwrap().result = Ok(json!({"schema_version":"2.0",
        "operation":"llm.task.submit.result","caller_idempotency_key":NEGATIVE_CALLER,
        "task_port_ref":MODULE_TASK_PORT_REF,"disposition":"agent_name_pool_exhausted",
        "admitted":false,"retryable":true,"retry_after_unix_ms":100,
        "execution_ref":null,"lifecycle_state":null,"display":null,
        "error":{"code":"agent_name_pool_exhausted","message":"No name available.","retryable":true}}));
    let response = rejected
        .submit
        .as_ref()
        .unwrap()
        .result
        .as_ref()
        .unwrap()
        .clone();
    for release in [Ok(true), Ok(false), Err("release.unknown")] {
        let result = rejected
            .finish_unsuccessful(
                NEGATIVE_RUN,
                NEGATIVE_CALLER,
                |_, _| panic!("a known rejection has no Task/report to get, pull or ACK"),
                || release,
            )
            .unwrap();
        assert_eq!(result.finish_disposition, "submission_rejected");
        assert!(result.terminal_disposition.is_none());
        assert_eq!(result.released(), release == Ok(true));
    }
    for mutation in 0..7 {
        let mut forged = response.clone();
        match mutation {
            0 => forged["caller_idempotency_key"] = json!("caller.other"),
            1 => forged["execution_ref"] = json!(negative_execution()),
            2 => forged["retryable"] = json!(false),
            3 => forged["retry_after_unix_ms"] = Value::Null,
            4 => forged["error"] = Value::Null,
            5 => forged["disposition"] = json!("invented_rejection"),
            6 => forged["display"] = json!({}),
            _ => unreachable!(),
        }
        rejected.submit.as_mut().unwrap().result = Ok(forged);
        assert!(
            rejected
                .finish_unsuccessful(
                    NEGATIVE_RUN,
                    NEGATIVE_CALLER,
                    |_, _| panic!("malformed rejection must not invent an execution"),
                    || panic!("malformed rejection must not release")
                )
                .is_err()
        );
    }
}

#[test]
fn missing_or_unknown_submit_response_never_becomes_a_rejection() {
    for missing in [false, true] {
        let mut records = negative_records();
        if missing {
            records.submit = None;
        } else {
            records.submit.as_mut().unwrap().result =
                Err("llm.workbench.private_tool.outcome_unknown");
        }
        assert!(
            records
                .finish_unsuccessful(
                    NEGATIVE_RUN,
                    NEGATIVE_CALLER,
                    |_, _| panic!("unknown submit does not authorize a new Task operation"),
                    || panic!("unknown submit is not proof of rejection")
                )
                .is_err()
        );
    }
}

#[test]
fn unsuccessful_finish_uses_original_ports_only_and_has_no_installable_persistence_path() {
    let source = include_str!("mod_store_review_workbench.rs");
    let finish = source
        .split("pub(crate) fn finish_unsuccessful_review(")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn persist_completed_review(")
        .next()
        .unwrap();
    assert!(finish.contains("self.records.lock()"));
    assert!(finish.contains("self.scope.task_request_attempt("));
    assert!(finish.contains(".release(&identity, &self.app.state::<DesktopLlmWorkbenchState>())"));
    for forbidden in [
        "persist_completed_review(",
        "RuntimeReviewMaterial {",
        "RuntimeReviewEvidence {",
        "confirm_local(",
        "activate_confirmed(",
        "capture_owner_scope(",
        "submit_with_private_tools",
    ] {
        assert!(
            !finish.contains(forbidden),
            "unexpected success/recovery path {forbidden}"
        );
    }
}

#[test]
fn never_prepared_release_uses_only_the_original_scope_and_preserves_its_result() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let records = ReviewCallRecords::default();
    let calls = AtomicUsize::new(0);
    for original in [
        Ok(true),
        Ok(false),
        Err("llm.workbench.runtime_unavailable"),
    ] {
        assert_eq!(
            records.release_unsubmitted(
                |_| panic!("no original loan exists before preparation"),
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    original
                },
            ),
            original
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn attempted_preparation_or_submission_without_original_response_is_not_releasable() {
    for (prepare_attempted, submit_attempted, error) in [
        (true, false, PREPARATION_UNKNOWN),
        (false, true, SUBMISSION_UNKNOWN),
        (true, true, SUBMISSION_UNKNOWN),
    ] {
        let records = ReviewCallRecords {
            prepare_attempted,
            submit_attempted,
            ..ReviewCallRecords::default()
        };
        assert_eq!(
            records.release_unsubmitted(
                |_| panic!("unknown preparation cannot release a loan"),
                || panic!("unknown preparation/submission cannot release the scope"),
            ),
            Err(error)
        );
    }
}

#[test]
fn scope_release_keeps_the_original_records_lock_against_concurrent_prepare() {
    use std::sync::{TryLockError, mpsc};
    use std::time::Duration;

    let records = Arc::new(Mutex::new(ReviewCallRecords::default()));
    let (entered, wait_entered) = mpsc::channel();
    let (finish, wait_finish) = mpsc::channel();
    let release_records = Arc::clone(&records);
    let release = std::thread::spawn(move || {
        let original = release_records.lock().unwrap();
        original.release_unsubmitted(
            |_| panic!("no original loan exists"),
            || {
                entered.send(()).unwrap();
                wait_finish.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(true)
            },
        )
    });
    wait_entered.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(records.try_lock(), Err(TryLockError::WouldBlock)));
    finish.send(()).unwrap();
    assert_eq!(release.join().unwrap(), Ok(true));
    assert!(!records.lock().unwrap().prepare_attempted);
}

#[test]
fn in_flight_prepare_blocks_release_then_preserves_unknown_instead_of_skipping_it() {
    use std::sync::{TryLockError, mpsc};
    use std::time::Duration;

    let records = Arc::new(Mutex::new(ReviewCallRecords::default()));
    let (entered, wait_entered) = mpsc::channel();
    let (finish, wait_finish) = mpsc::channel();
    let prepare_records = Arc::clone(&records);
    let prepare = std::thread::spawn(move || {
        let mut original = prepare_records.lock().unwrap();
        original.prepare_attempted = true;
        entered.send(()).unwrap();
        wait_finish.recv_timeout(Duration::from_secs(10)).unwrap();
    });
    wait_entered.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(records.try_lock(), Err(TryLockError::WouldBlock)));
    let release_records = Arc::clone(&records);
    let release = std::thread::spawn(move || {
        let original = release_records.lock().unwrap();
        original.release_unsubmitted(
            |_| panic!("a lost preparation response is not an original registration"),
            || panic!("a lost preparation response must not release the scope"),
        )
    });
    finish.send(()).unwrap();
    prepare.join().unwrap();
    assert_eq!(release.join().unwrap(), Err(PREPARATION_UNKNOWN));
}

#[test]
fn production_prepare_and_release_share_records_lock_and_native_release_gate() {
    let source = include_str!("mod_store_review_workbench.rs");
    let prepare = source
        .split("pub(crate) fn prepare(")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn release_unsubmitted(")
        .next()
        .unwrap();
    assert!(
        prepare.find("self.records.lock()").unwrap()
            < prepare.find("records.prepare_attempted = true").unwrap()
    );
    assert!(
        prepare.find("records.prepare_attempted = true").unwrap()
            < prepare.find("self.scope.prepare_private_tools(").unwrap()
    );
    let release = source
        .split("pub(crate) fn release_unsubmitted(")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn submit(")
        .next()
        .unwrap();
    assert!(
        release.find("self.records.lock()").unwrap()
            < release.find("records.release_unsubmitted(").unwrap()
    );
    assert!(release.contains(".release(&identity, &self.app.state::<DesktopLlmWorkbenchState>())"));
    assert!(!release.contains("records.prepare_attempted ="));
    assert!(!release.contains("records.submit_attempted ="));
}

#[test]
fn incomplete_or_unknown_persistence_never_enters_release() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = AtomicUsize::new(0);
    for error in [
        INCOMPLETE,
        SUBMISSION_UNKNOWN,
        "mod_store.database_uncertain",
    ] {
        let result = finish_persisted_review::<()>(Err(error), || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        });
        assert_eq!(result, Err(error));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn durable_success_survives_busy_or_failed_cleanup_without_claiming_release() {
    for release in [Ok(false), Err("llm.workbench.response_unknown")] {
        assert_eq!(
            finish_persisted_review(Ok("original durable preview"), || release),
            Ok(("original durable preview", ReviewGrantRelease::from_original(release)))
        );
    }
    assert_eq!(
        finish_persisted_review(Ok("original durable preview"), || Ok(true)),
        Ok(("original durable preview", ReviewGrantRelease::from_original(Ok(true))))
    );
}

#[test]
fn release_diagnosis_is_allowlisted_and_never_turns_unknown_into_retirement() {
    for (code, category) in [
        ("llm.workbench.identity_changed", "scope_changed"),
        ("llm.workbench.task_interrupted_by_restart", "session_changed"),
        ("llm.workbench.response_invalid", "invalid_response"),
        ("llm.workbench.state_unavailable", "unavailable"),
        ("private-error-must-not-be-projected", "unclassified"),
    ] {
        assert_eq!(serde_json::to_value(ReviewGrantRelease::from_original(Err(code))).unwrap(),
            json!({"released":false,"release_state":"unconfirmed","release_error":category}));
    }
}

#[test]
fn frozen_archive_review_requests_only_native_readable_evidence_and_standard_summary() {
    let binding = yichen_mod_store::OwnedArchiveBinding {
        pending_id: "pending-fixture".into(),
        package_kind: yichen_contracts::ModPackageKind::ConversationPlugin,
        package_id: "test.readonly".into(), version: "1.0".into(),
        zip_sha256: "a".repeat(64), owner_content_sha256: "b".repeat(64),
        handbook_ref: "handbooks/conversation_plugin_install.md".into(),
        members: vec![yichen_mod_store::RuntimeMemberDigest {
            path: "member.json".into(), size_bytes: 2, sha256: "c".repeat(64),
        }],
    };
    let request = owned_archive_review_request(&binding, NEGATIVE_RUN, NEGATIVE_CALLER).unwrap();
    assert_eq!(request["business_input"]["package_review"]["owned_archive"], json!(binding));
    assert_eq!(request["asset_bindings"], json!([]));
    let goal = request["goal"].as_str().unwrap();
    assert!(REVIEW_HANDLERS.iter().all(|handler| goal.contains(*handler)));
    assert!(goal.contains("every non-image member") && goal.contains("next_offset") && goal.contains("proposal.summary"));
    let contract = request["acceptance_contract"].to_string();
    assert!(contract.contains("native-verified") && contract.contains("do not claim independent rehashing"));
    assert!(!goal.contains("result_summary") && !contract.contains("result_summary"));
}

fn bindings() -> Vec<PrivateToolBinding> {
    REVIEW_HANDLERS
        .iter()
        .map(|handler| PrivateToolBinding {
            package_id: REVIEW_PACKAGE_ID.to_owned(),
            package_version: REVIEW_PACKAGE_VERSION,
            package_digest: "a".repeat(64),
            handler_ref: (*handler).to_owned(),
            host_operation: HOST_OPERATION.to_owned(),
            max_result_bytes: MAX_RESULT_BYTES,
        })
        .collect()
}

#[test]
fn review_declaration_uses_exact_packaged_worker_tuple_and_only_readonly_tools() {
    let declaration = review_declaration().unwrap();
    assert_eq!(declaration.module_id(), MODSTORE_MODULE_ID);
    assert_eq!(declaration.module_version(), env!("CARGO_PKG_VERSION"));
    assert_eq!(
        declaration.declaration_ref(),
        MODSTORE_REVIEW_DECLARATION_REF
    );
    assert_eq!(
        declaration.feature_slices(),
        &REVIEW_FEATURES.into_iter().map(str::to_owned).collect()
    );
    assert_eq!(
        declaration.task_type_ids(),
        &[MODSTORE_REVIEW_TASK_TYPE.to_owned()].into_iter().collect()
    );
    let draft = declaration.private_tools().unwrap();
    let package = &draft["packages"][0];
    assert_eq!(draft["schema_version"], "1.0");
    assert_eq!(draft["packages"].as_array().unwrap().len(), 1);
    assert_eq!(package["package_id"], REVIEW_PACKAGE_ID);
    assert_eq!(package["package_version"], REVIEW_PACKAGE_VERSION);
    let worker: Value = serde_json::from_str(include_str!(
        "../../../../tool_packages/modules/yichen.modstore/frontend/tool-workers.json"
    ))
    .unwrap();
    assert_eq!(worker["module_id"], MODSTORE_MODULE_ID);
    assert_eq!(worker["modules"][0]["module_ref"], REVIEW_WORKER_MODULE);
    let exports = worker["modules"][0]["exports"].as_array().unwrap();
    let tools = package["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    assert_eq!(exports.len(), 4);
    for (index, (tool, export)) in tools.iter().zip(exports).enumerate() {
        assert_eq!(tool["handler_ref"], REVIEW_HANDLERS[index]);
        assert_eq!(tool["name"], REVIEW_HANDLERS[index]);
        assert_eq!(tool["host_operation"], HOST_OPERATION);
        assert_eq!(tool["handler_ref"], export["handler_ref"]);
        assert_eq!(tool["host_operation"], export["host_operation"]);
        assert_eq!(package["package_id"], export["package_id"]);
        assert_eq!(package["package_version"], export["package_version"]);
        assert_eq!(tool["max_result_bytes"], MAX_RESULT_BYTES);
        assert_eq!(tool["timeout_ms"], TOOL_TIMEOUT_MS);
        assert_eq!(tool["required_capabilities"], json!([]));
        assert_eq!(tool["argument_schema"]["additionalProperties"], false);
        assert!(tool.get("completes_run_on_success").is_none());
        assert_eq!(
            package["reservations"][index]["handler_ref"],
            tool["handler_ref"]
        );
        assert_eq!(
            package["reservations"][index]["reservation"]["model_projection_bytes"],
            MAX_RESULT_BYTES
        );
        assert!(
            package["reservations"][index]["reservation"]
                .get("database_write_bytes")
                .is_none()
        );
    }
    assert_eq!(
        tools[1]["argument_schema"]["properties"]["limit"]["maximum"],
        MAX_LIST_ITEMS
    );
    for tool in &tools[2..] {
        assert_eq!(
            tool["argument_schema"]["properties"]["limit"]["maximum"],
            MAX_PAGE_BYTES
        );
        assert_eq!(
            tool["argument_schema"]["properties"]["offset"]["maximum"],
            MAX_SAFE_INTEGER
        );
    }
}

#[test]
fn review_bindings_reject_extra_mutation_budget_version_digest_or_handler_changes() {
    let original = bindings();
    let mut reordered = original.clone();
    reordered.reverse();
    assert_eq!(exact_review_bindings(&reordered).unwrap(), original);
    assert!(exact_review_bindings(&original[..3]).is_err());
    let mut extra = original.clone();
    extra.push(original[0].clone());
    assert!(exact_review_bindings(&extra).is_err());
    for change in 0..8 {
        let mut invalid = original.clone();
        match change {
            0 => invalid[0].handler_ref = "modstore.review.write".to_owned(),
            1 => invalid[0].package_id = "other.package".to_owned(),
            2 => invalid[0].package_version += 1,
            3 => invalid[0].host_operation = "modstore.install".to_owned(),
            4 => invalid[0].max_result_bytes += 1,
            5 => invalid[0].package_digest = "b".repeat(64),
            6 => invalid[0].handler_ref = invalid[1].handler_ref.clone(),
            7 => {
                for binding in &mut invalid {
                    binding.package_digest = "G".repeat(64);
                }
            }
            _ => unreachable!(),
        }
        assert!(
            exact_review_bindings(&invalid).is_err(),
            "mutation {change}"
        );
    }
}

#[test]
fn original_submit_record_preserves_known_rejection_and_unknown_without_inventing_admission() {
    let response = json!({"schema_version":"2.0", "operation":"llm.task.submit.result",
        "caller_idempotency_key":"review.capacity-test", "task_port_ref":MODULE_TASK_PORT_REF,
        "disposition":"agent_name_pool_exhausted", "admitted":false, "retryable":true,
        "retry_after_unix_ms":100, "execution_ref":null, "lifecycle_state":null,
        "display":null, "error":{"code":"capacity.exhausted"}});
    let mut records = ReviewCallRecords {
        submit_attempted: true,
        submit: Some(ModuleTaskDispatchAttempt {
            canonical_request: json!({"schema_version":"2.0", "operation":"llm.task.submit",
                "task_port_ref":MODULE_TASK_PORT_REF, "external_task_ref":"review.capacity-test",
                "caller_idempotency_key":"review.capacity-test"}),
            result: Ok(response.clone()),
        }),
        ..ReviewCallRecords::default()
    };
    assert_eq!(records.original_submit_response(), Ok(response.clone()));
    assert_eq!(records.original_submit_response(), Ok(response));
    assert_eq!(
        admitted_execution(
            records.submit.as_ref().unwrap(),
            "review.capacity-test",
            "review.capacity-test"
        ),
        Err(NOT_ADMITTED)
    );
    records.submit.as_mut().unwrap().result = Err("llm.workbench.private_tool.outcome_unknown");
    assert_eq!(
        records.original_submit_response(),
        Err("llm.workbench.private_tool.outcome_unknown")
    );
    assert_eq!(
        admitted_execution(
            records.submit.as_ref().unwrap(),
            "review.capacity-test",
            "review.capacity-test"
        ),
        Err("llm.workbench.private_tool.outcome_unknown")
    );
    assert!(records.material.is_none());
    assert!(records.evidence.is_none());
    records.submit = None;
    assert_eq!(records.original_submit_response(), Err(SUBMISSION_UNKNOWN));
}

#[test]
fn review_run_capture_and_persistence_signatures_do_not_accept_a_replacement_store() {
    let _: fn(
        &AppHandle,
        &AuthenticatedInterconnectScope,
        Arc<PostgresModStore>,
        &str,
    ) -> Result<ModStoreReviewWorkbenchRun, &'static str> = ModStoreReviewWorkbenchRun::capture;
    let _: fn(
        &ModStoreReviewWorkbenchRun,
        &DesktopComponentPackageInstallState,
    ) -> Result<RuntimeInstallPreview, &'static str> =
        ModStoreReviewWorkbenchRun::persist_completed_review;
}

#[test]
fn review_run_source_contract_captures_subject_and_persistence_from_one_original_store() {
    let source = include_str!("mod_store_review_workbench.rs");
    let capture = source
        .split("pub(crate) fn capture(")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn run_ref(")
        .next()
        .unwrap();
    assert!(!capture.contains("subject: Arc<ModStoreRuntimeReviewSubject>"));
    assert!(capture.contains("original_store: Arc<PostgresModStore>"));
    assert!(capture.contains(".capture_pending_review("));
    assert!(capture.contains("captured_host,"));
    assert!(capture.contains("&original_store,"));
    assert!(capture.contains("            original_store,"));
    assert!(
        capture.find(".capture_pending_review(").unwrap()
            < capture.find("ReviewOwner::new(subject)").unwrap()
    );
    assert!(!capture.contains("authenticated_interconnect_scope()"));
    assert!(!capture.contains(".mod_store("));

    let persist = source
        .split("pub(crate) fn persist_completed_review(")
        .nth(1)
        .unwrap()
        .split("fn execution_ref(")
        .next()
        .unwrap();
    assert!(!persist.contains("store: &PostgresModStore"));
    assert!(persist.contains("&self.original_store,"));
    assert!(persist.contains("let ModStoreReviewSubject::Component(subject) = self.owner.subject.as_ref()"));
    assert!(persist.contains("&self.original_store,\n            subject,\n            &CompletedReview(self),"));
    let archive = persist.split("pub(crate) fn persist_owned_archive_review_and_release(").nth(1).unwrap();
    assert!(archive.contains("let ModStoreReviewSubject::Archive(subject) = self.owner.subject.as_ref()"));
    let stages = ["self.original_store.record_owned_archive_review_material(",
        "self.original_store.owned_archive_review(", "self.acknowledge_durable_review(",
        "self.original_store.accept_owned_archive_review("];
    assert!(stages.windows(2).all(|pair| archive.find(pair[0]).unwrap() < archive.find(pair[1]).unwrap()));
    assert!(!persist.contains(".mod_store("));
    assert!(!persist.contains("mod_store_for_workspace("));
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::component_package_install::{
        capture_review_subject_fixture, require_review_coverage_fixture,
    };
    use crate::component_user_data::loan::tests::NativeFixture;
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    use yichen_contracts::{
        COMPONENT_RUNTIME_CONTRACT_VERSION, COMPONENT_RUNTIME_DESCRIPTOR_PATH,
        COMPONENT_RUNTIME_RENDERER_VERSION, COMPONENT_RUNTIME_SDK_VERSION, ComponentAuthorManifest,
        ComponentAuthorRenderTarget, ComponentPackageKind, ComponentRuntimeArtifactDescriptor,
        ComponentRuntimeAssetDeclaration, ComponentRuntimeAssetRole,
        ComponentRuntimePackageMetadata, ComponentRuntimeRenderer, ComponentTrustLevel,
    };
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn sha256(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    // Reuse the original minimal retired-journal test materials, never register
    // that retired component or use an author installation as a runtime fixture.
    fn fixture_zip() -> Vec<u8> {
        let mut manifest: ComponentAuthorManifest = serde_json::from_str(
            &include_str!(
                "../../../../crates/yichen-components/tests/fixtures/retired-journal/component.json"
            )
            .replace("yichen.journal", "user.review_fixture"),
        )
        .unwrap();
        manifest.trust_level = ComponentTrustLevel::TrustedLocal;
        manifest.provider_id = "provider.review_fixture".to_owned();
        manifest.content.render_targets = manifest
            .content
            .render_targets
            .iter()
            .map(|target| ComponentAuthorRenderTarget::TrustedLocalBundle {
                render_target_id: target.render_target_id().to_owned(),
                bundle_id: "user.review_fixture.bundle".to_owned(),
                export_id: "Renderer".to_owned(),
            })
            .collect();
        let metadata = ComponentRuntimePackageMetadata {
            schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
            package_id: "component.user.review_fixture.0_1_0".to_owned(),
            package_kind: ComponentPackageKind::Component,
            component_id: manifest.component_id.clone(),
            component_version: manifest.component_version.clone(),
            author_manifest_file: "component.json".to_owned(),
            runtime_descriptor_file: COMPONENT_RUNTIME_DESCRIPTOR_PATH.to_owned(),
            contains_user_data: false,
            requires_llm_review: true,
            requires_user_confirmation: true,
        };
        let mut members: Vec<(String, Vec<u8>, ComponentRuntimeAssetRole, &str)> = vec![
            (
                "component.json".to_owned(),
                serde_json::to_vec(&manifest).unwrap(),
                ComponentRuntimeAssetRole::AuthorManifest,
                "application/json",
            ),
            (
                "manifest.json".to_owned(),
                serde_json::to_vec(&metadata).unwrap(),
                ComponentRuntimeAssetRole::PackageManifest,
                "application/json",
            ),
            (
                "README.md".to_owned(),
                "a\u{4e2d}\u{6587}b".repeat(3000).into_bytes(),
                ComponentRuntimeAssetRole::Documentation,
                "text/markdown",
            ),
            (
                "COMPONENT.md".to_owned(),
                b"# Synthetic review contract\n".to_vec(),
                ComponentRuntimeAssetRole::Documentation,
                "text/markdown",
            ),
        ];
        for (path, schema) in [
            (
                "schemas/document-inspect.input.schema.json",
                include_str!(
                    "../../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/document-inspect.input.schema.json"
                ),
            ),
            (
                "schemas/document-inspect.output.schema.json",
                include_str!(
                    "../../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/document-inspect.output.schema.json"
                ),
            ),
            (
                "schemas/document-patch.input.schema.json",
                include_str!(
                    "../../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/document-patch.input.schema.json"
                ),
            ),
            (
                "schemas/document-patch.output.schema.json",
                include_str!(
                    "../../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/document-patch.output.schema.json"
                ),
            ),
            (
                "schemas/instance-status.schema.json",
                include_str!(
                    "../../../../crates/yichen-components/tests/fixtures/retired-journal/schemas/instance-status.schema.json"
                ),
            ),
        ] {
            members.push((
                path.to_owned(),
                schema.as_bytes().to_vec(),
                ComponentRuntimeAssetRole::Schema,
                "application/json",
            ));
        }
        let script = b"(() => { void 0; })();\n".to_vec();
        let script_path = format!("renderers/{}.js", sha256(&script));
        let style = b".review-fixture { color: inherit; }\n".to_vec();
        let style_path = format!("renderers/{}.css", sha256(&style));
        members.push((
            script_path.clone(),
            script,
            ComponentRuntimeAssetRole::RendererScript,
            "text/javascript",
        ));
        members.push((
            style_path.clone(),
            style,
            ComponentRuntimeAssetRole::RendererStyle,
            "text/css",
        ));
        let descriptor = ComponentRuntimeArtifactDescriptor {
            schema_version: COMPONENT_RUNTIME_CONTRACT_VERSION,
            sdk_version: COMPONENT_RUNTIME_SDK_VERSION.to_owned(),
            renderer_runtime_version: COMPONENT_RUNTIME_RENDERER_VERSION.to_owned(),
            package_id: metadata.package_id,
            component_id: manifest.component_id,
            component_version: manifest.component_version,
            provider_id: manifest.provider_id,
            author_manifest_path: "component.json".to_owned(),
            renderers: manifest
                .content
                .render_targets
                .iter()
                .map(|target| ComponentRuntimeRenderer {
                    render_target_id: target.render_target_id().to_owned(),
                    bundle_id: "user.review_fixture.bundle".to_owned(),
                    export_id: "Renderer".to_owned(),
                    script_path: script_path.clone(),
                    style_path: style_path.clone(),
                })
                .collect(),
            private_tools: None,
            assets: members
                .iter()
                .map(
                    |(path, bytes, role, mime)| ComponentRuntimeAssetDeclaration {
                        path: path.clone(),
                        role: *role,
                        mime: (*mime).to_owned(),
                        sha256: sha256(bytes),
                        size_bytes: bytes.len() as u64,
                    },
                )
                .collect(),
        };
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(0o644);
        let descriptor_bytes = serde_json::to_vec(&descriptor).unwrap();
        for (path, bytes) in members
            .iter()
            .map(|(path, bytes, _, _)| (path.as_str(), bytes.as_slice()))
            .chain(std::iter::once((
                COMPONENT_RUNTIME_DESCRIPTOR_PATH,
                descriptor_bytes.as_slice(),
            )))
        {
            writer.start_file(path, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn subject(fixture: &NativeFixture) -> Arc<ModStoreRuntimeReviewSubject> {
        capture_review_subject_fixture(
            fixture.scope.clone(),
            "component-host:review-fixture",
            "pending.review-fixture",
            &fixture_zip(),
        )
        .unwrap()
    }

    #[test]
    fn review_owner_exclusively_moves_original_subject_and_rejects_second_loan_or_scope() {
        let fixture = NativeFixture::new();
        let original = subject(&fixture);
        let alias = Arc::clone(&original);
        assert!(matches!(ReviewOwner::new(original), Err(SUBJECT_SHARED)));
        let old_weak = Arc::downgrade(&alias);
        let owner = ReviewOwner::new(alias).unwrap();
        assert!(old_weak.upgrade().is_none());
        let authorize = |scope: &AuthenticatedInterconnectScope,
                         declaration: &ModuleWorkbenchDeclaration,
                         feature,
                         task_type| {
            owner.authorize(
                scope,
                declaration,
                owner.subject.owner_instance_ref(),
                feature,
                task_type,
            )
        };
        assert!(authorize(&fixture.scope, &owner.declaration, None, None).is_ok());
        assert!(
            authorize(
                &fixture.scope,
                &owner.declaration,
                Some("llm.task.submit"),
                Some(MODSTORE_REVIEW_TASK_TYPE)
            )
            .is_ok()
        );
        for feature in ["llm.control.apply", "llm.task.cancel", "llm.task.list"] {
            assert!(authorize(&fixture.scope, &owner.declaration, Some(feature), None).is_err());
        }
        assert!(
            authorize(
                &fixture.scope,
                &owner.declaration,
                Some("llm.task.submit"),
                None
            )
            .is_err()
        );
        assert!(
            authorize(
                &fixture.scope,
                &owner.declaration,
                Some("llm.task.submit"),
                Some("other.review")
            )
            .is_err()
        );
        let mut other_scope = fixture.scope.clone();
        other_scope.epoch.push_str("-changed");
        assert!(authorize(&other_scope, &owner.declaration, None, None).is_err());
        other_scope = fixture.scope.clone();
        other_scope.native.personal_workspace_id.push_str("-other");
        assert!(
            owner
                .capture_private_resources(&other_scope, "loan.original")
                .is_err()
        );
        let other_declaration = ModuleWorkbenchDeclaration::new(
            MODSTORE_MODULE_ID,
            "4",
            MODSTORE_REVIEW_DECLARATION_REF,
            &REVIEW_FEATURES,
            &[MODSTORE_REVIEW_TASK_TYPE],
            owner.declaration.private_tools().cloned(),
        )
        .unwrap();
        assert!(authorize(&fixture.scope, &other_declaration, None, None).is_err());
        let holdings = owner
            .capture_private_resources(&fixture.scope, "loan.original")
            .unwrap();
        assert!(holdings.execution.is_none());
        assert!(holdings.owner.is_none());
        assert!(holdings.owner_task_scopes.is_empty());
        assert!(holdings.owner_handoff.is_none());
        assert!(holdings.worker_module.is_none());
        assert!(holdings.readonly_inputs.is_empty());
        assert!(holdings.task_source.is_none());
        assert!(holdings.handoff_source.is_none());
        assert!(
            owner
                .capture_private_resources(&fixture.scope, "loan.other")
                .is_err()
        );
        assert_eq!(
            owner
                .capture_private_readonly_inputs(&fixture.scope, "loan.original", &bindings())
                .unwrap()
                .len(),
            2
        );
        assert!(
            owner
                .capture_private_readonly_inputs(&fixture.scope, "loan.other", &bindings())
                .is_err()
        );
        assert!(
            owner
                .capture_private_readonly_inputs(&fixture.scope, "loan.original", &bindings()[..3])
                .is_err()
        );
    }

    #[test]
    fn review_sources_preserve_utf8_bytes_original_coverage_and_handbook_identity() {
        let fixture = NativeFixture::new();
        let owner = ReviewOwner::new(subject(&fixture)).unwrap();
        let package = PackageInput(Arc::clone(&owner.subject));
        let handbook = HandbookInput(Arc::clone(&owner.subject));
        let incomplete = || {
            assert_eq!(
                require_review_coverage_fixture(owner.subject.component()),
                Err("mod_store.runtime_review_materials_incomplete")
            )
        };
        incomplete();
        let described = package.describe(&fixture.identity).unwrap();
        assert_eq!(described["zip_sha256"], owner.subject.frozen().zip_sha256);
        assert_eq!(described["handbook_ref"], HANDBOOK_ENTRY);
        let mut offset = 0;
        let mut listed = Vec::new();
        loop {
            let page = package.list(&fixture.identity, offset, 2).unwrap();
            assert_eq!(page.offset, offset);
            listed.extend(page.items);
            offset = page.next_offset;
            if page.complete {
                break;
            }
        }
        assert_eq!(listed.len(), owner.subject.frozen().material.members.len());
        incomplete();
        let page = package
            .read_text_page(&fixture.identity, "README.md", 0, 5)
            .unwrap();
        assert_eq!(page.text, "a\u{4e2d}");
        assert_eq!(page.next_offset, 4);
        assert_eq!(page.text.len(), 4);
        assert!(
            package
                .read_text_page(&fixture.identity, "README.md", 2, MAX_PAGE_BYTES)
                .is_err()
        );
        assert!(
            package
                .read_text_page(&fixture.identity, "README.md", 0, MAX_PAGE_BYTES + 1)
                .is_err()
        );
        assert!(
            package
                .read_text_page(&fixture.identity, "../outside", 0, MAX_PAGE_BYTES)
                .is_err()
        );
        package
            .read_text_page(&fixture.identity, "README.md", 8192, MAX_PAGE_BYTES)
            .unwrap();
        incomplete();
        for (path, bytes) in owner.subject.package().members() {
            let mut offset = 0;
            let mut collected = Vec::new();
            loop {
                let page = package
                    .read_text_page(&fixture.identity, path, offset, MAX_PAGE_BYTES)
                    .unwrap();
                assert_eq!(page.offset, offset);
                assert_eq!(page.total_bytes, bytes.len() as u64);
                assert!(page.text.len() <= MAX_PAGE_BYTES as usize);
                collected.extend_from_slice(page.text.as_bytes());
                offset = page.next_offset;
                if page.complete {
                    break;
                }
            }
            assert_eq!(collected.as_slice(), bytes.as_ref());
        }
        incomplete();
        assert!(handbook.describe(&fixture.identity).is_err());
        assert!(handbook.list(&fixture.identity, 0, 1).is_err());
        for alias in [
            "@handbook",
            "component_install.md",
            "00_project_guidance/handbooks/component_install.md",
        ] {
            assert!(
                handbook
                    .read_text_page(&fixture.identity, alias, 0, MAX_PAGE_BYTES)
                    .is_err()
            );
        }
        let mut offset = 0;
        let mut actual = Vec::new();
        loop {
            let page = handbook
                .read_text_page(&fixture.identity, HANDBOOK_ENTRY, offset, MAX_PAGE_BYTES)
                .unwrap();
            actual.extend_from_slice(page.text.as_bytes());
            offset = page.next_offset;
            if page.complete {
                break;
            }
        }
        assert_eq!(
            actual.as_slice(),
            include_bytes!("../../../../assets/help/component-install.md")
        );
        assert!(require_review_coverage_fixture(owner.subject.component()).is_ok());
        fixture
            .identity
            .handle_logout(
                yichen_contracts::CommandEnvelope::new(
                    ipc::fresh_trace().unwrap(),
                    ipc::random_hex(12).unwrap(),
                    crate::auth::IDENTITY_LOGOUT_COMMAND,
                    yichen_contracts::IdentityLogoutRequest {},
                )
                .unwrap(),
            )
            .unwrap();
        assert!(package.describe(&fixture.identity).is_err());
        assert!(
            package
                .read_text_page(&fixture.identity, "README.md", 0, MAX_PAGE_BYTES)
                .is_err()
        );
        assert!(
            handbook
                .read_text_page(&fixture.identity, HANDBOOK_ENTRY, 0, MAX_PAGE_BYTES)
                .is_err()
        );
    }

    struct SyntheticAttempts {
        submit: ModuleTaskDispatchAttempt,
        get: ModuleTaskDispatchAttempt,
        pull: ModuleTaskDispatchAttempt,
    }

    const RUN_REF: &str = "modstore-review:synthetic-test-only";
    const CALLER_KEY: &str = "modstore.review.synthetic-test-only";

    impl SyntheticAttempts {
        fn new(subject: &ModStoreRuntimeReviewSubject) -> Self {
            let execution_ref = format!("task:{}", "b".repeat(64));
            let report_ref = format!("terminal-report:{}", "c".repeat(64));
            let mut request = component_review_request(subject, RUN_REF, CALLER_KEY).unwrap();
            request.as_object_mut().unwrap().remove("task_type_id");
            request["schema_version"] = json!("2.0");
            request["operation"] = json!("llm.task.submit");
            request["task_port_ref"] = json!(MODULE_TASK_PORT_REF);
            request["context"]["original_test_marker"] = json!("preserved-not-reconstructed");
            Self {
                submit: ModuleTaskDispatchAttempt {
                    canonical_request: request,
                    result: Ok(
                        json!({"schema_version":"2.0", "operation":"llm.task.submit.result",
                        "caller_idempotency_key":CALLER_KEY, "task_port_ref":MODULE_TASK_PORT_REF,
                        "disposition":"admitted", "admitted":true, "retryable":false,
                        "retry_after_unix_ms":null, "execution_ref":execution_ref,
                        "lifecycle_state":"queued", "display":{}, "error":null}),
                    ),
                },
                get: ModuleTaskDispatchAttempt {
                    canonical_request: json!({"schema_version":"2.0", "operation":"llm.task.get", "execution_ref":execution_ref}),
                    result: Ok(
                        json!({"schema_version":"2.0", "operation":"llm.task.get.result",
                        "execution_ref":execution_ref, "disposition":"final", "error":null,
                        "task":{"execution_ref":execution_ref, "task_port_ref":MODULE_TASK_PORT_REF,
                            "lifecycle_state":"terminal", "terminal_disposition":"completed"}}),
                    ),
                },
                pull: ModuleTaskDispatchAttempt {
                    canonical_request: json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.pull", "execution_ref":execution_ref, "limit":1}),
                    result: Ok(
                        json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.pull.result",
                        "reports":[{"schema_version":"terminal-report.v1", "report_ref":report_ref,
                            "execution_ref":execution_ref, "external_task_ref":RUN_REF, "task_port_ref":MODULE_TASK_PORT_REF,
                            "terminal_disposition":"completed", "acceptance_coverage_verified":true,
                            "required_evidence_committed":true, "structured_self_review_committed":true,
                            "result_summary":"Synthetic contract-only assessment; not a model run."}]}),
                    ),
                },
            }
        }

        fn material(
            &self,
            subject: &ModStoreRuntimeReviewSubject,
        ) -> Result<RuntimeReviewMaterial, &'static str> {
            let material = original_attempt_material(
                RUN_REF,
                CALLER_KEY,
                &self.submit,
                &self.get,
                &self.pull,
                10,
            )?;
            material.validate_binding(&subject.frozen().pending_id, &subject.frozen().zip_sha256, &subject.frozen().material)
                .map_err(|_| INVALID)?;
            Ok(material)
        }
    }

    #[test]
    fn synthetic_original_attempts_bind_real_package_and_never_promote_errors_or_other_tasks() {
        let fixture = NativeFixture::new();
        let subject = subject(&fixture);
        let original = SyntheticAttempts::new(&subject);
        let material = original.material(&subject).unwrap();
        assert_eq!(material.original_request, original.submit.canonical_request);
        assert_eq!(
            material.original_request["context"]["original_test_marker"],
            "preserved-not-reconstructed"
        );
        assert_eq!(
            material.original_task,
            *original.get.result.as_ref().unwrap()
        );
        assert_eq!(
            material.original_report,
            original.pull.result.as_ref().unwrap()["reports"][0]
        );
        for operation in 0..3 {
            let mut invalid = SyntheticAttempts::new(&subject);
            let attempt = match operation {
                0 => &mut invalid.submit,
                1 => &mut invalid.get,
                _ => &mut invalid.pull,
            };
            attempt.result = Err("llm.workbench.private_tool.outcome_unknown");
            assert_eq!(
                invalid.material(&subject),
                Err("llm.workbench.private_tool.outcome_unknown")
            );
        }
        for mutation in 0..12 {
            let mut invalid = SyntheticAttempts::new(&subject);
            match mutation {
                0 => {
                    invalid.submit.canonical_request["business_input"]["package_review"]["zip_sha256"] =
                        json!("f".repeat(64))
                }
                1 => {
                    invalid.submit.canonical_request["business_input"]["package_review"]["pending_id"] =
                        json!("pending.other")
                }
                2 => {
                    invalid.submit.canonical_request["business_input"]["package_review"]["permissions_digest"] =
                        json!("f".repeat(64))
                }
                3 => {
                    invalid.submit.canonical_request["business_input"]["package_review"]["version_digest"] =
                        json!("f".repeat(64))
                }
                4 => invalid.submit.result.as_mut().unwrap()["admitted"] = json!(false),
                5 => {
                    invalid.get.result.as_mut().unwrap()["task"]["terminal_disposition"] =
                        json!("failed")
                }
                6 => {
                    invalid.get.canonical_request["execution_ref"] =
                        json!(format!("task:{}", "d".repeat(64)))
                }
                7 => {
                    invalid.pull.result.as_mut().unwrap()["reports"][0]["external_task_ref"] =
                        json!("other.task")
                }
                8 => {
                    invalid.pull.result.as_mut().unwrap()["reports"][0]["structured_self_review_committed"] =
                        json!(false)
                }
                9 => invalid.pull.result.as_mut().unwrap()["reports"] = json!([]),
                10 => {
                    invalid.pull.canonical_request["execution_ref"] =
                        json!(format!("task:{}", "d".repeat(64)))
                }
                11 => invalid.get.result.as_mut().unwrap()["disposition"] = json!("found"),
                _ => unreachable!(),
            }
            assert!(invalid.material(&subject).is_err(), "mutation {mutation}");
        }
        let key = format!("{CALLER_KEY}.ack");
        let mut ack = ModuleTaskDispatchAttempt {
            canonical_request: json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.ack",
                "caller_idempotency_key":key, "report_ref":material.report_ref, "disposition":"accepted", "reason":null}),
            result: Ok(
                json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.ack.result",
                "caller_idempotency_key":key, "report_ref":material.report_ref, "disposition":"accepted",
                "acknowledged":true, "acknowledged_at_unix_ms":11, "error":null}),
            ),
        };
        let evidence = evidence_from_original_ack(&material, &key, &ack, 12).unwrap();
        assert_eq!(evidence.acknowledgement_request, ack.canonical_request);
        assert_eq!(
            evidence.acknowledgement_response,
            *ack.result.as_ref().unwrap()
        );
        ack.canonical_request["reason"] = json!("guessed reason");
        assert!(evidence_from_original_ack(&material, &key, &ack, 12).is_err());
        ack.canonical_request["reason"] = Value::Null;
        ack.result.as_mut().unwrap()["report_ref"] =
            json!(format!("terminal-report:{}", "d".repeat(64)));
        assert!(evidence_from_original_ack(&material, &key, &ack, 12).is_err());
        ack.result = Err("llm.workbench.private_tool.outcome_unknown");
        assert_eq!(
            evidence_from_original_ack(&material, &key, &ack, 12),
            Err("llm.workbench.private_tool.outcome_unknown")
        );
    }
}
