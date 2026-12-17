use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

#[cfg(windows)]
#[path = "sequence_mcp_tests.rs"]
mod native_sequence_mcp;
#[cfg(windows)]
#[path = "task_draft_tests.rs"]
mod native_task_draft;

fn caller(instance: &str) -> NativeCallerScope {
    NativeCallerScope::new(
        "owner-1",
        "workspace-1",
        PrivateToolCallerKind::Component,
        "component.test",
        instance,
    )
    .expect("native caller")
}

fn authority(instance: &str) -> NativeResultAuthority {
    NativeResultAuthority::from_authenticated_window(caller(instance), "main")
        .expect("native authenticated main")
}

fn declaration() -> PrivateToolDeclaration {
    PrivateToolDeclaration {
        task_port_ref: "port.test".to_owned(),
        caller_idempotency_key: "submission-1".to_owned(),
        declaration_sha256: "a".repeat(64),
        bindings: vec![PrivateToolBinding {
            package_id: "caller.tools".to_owned(),
            package_version: 1,
            package_digest: "b".repeat(64),
            handler_ref: "caller.write".to_owned(),
            host_operation: "llm.workbench.tool_packages.call".to_owned(),
            max_result_bytes: 16_384,
        }],
    }
}

fn root(name: &str) -> NativeRootBinding {
    NativeRootBinding {
        parent_request_id: format!("private-tool:{name}"),
        root_execution_id: format!("root-{name}"),
        public_execution_ref: format!("task:{name}"),
        external_task_ref: None,
    }
}

fn execution(root: &NativeRootBinding, execution_id: &str) -> AuthorizedExecution {
    AuthorizedExecution::new(
        root.clone(),
        execution_id,
        7,
        Some("owner-epoch-1".to_owned()),
    )
    .expect("native kernel-derived execution")
}

fn request(execution_id: &str, operation: PrivateToolOperation) -> GenericTransportRequest {
    GenericTransportRequest {
        schema_version: "1.0".to_owned(),
        operation,
        package_id: "caller.tools".to_owned(),
        package_version: 1,
        package_digest: "b".repeat(64),
        handler_ref: "caller.write".to_owned(),
        host_operation: "llm.workbench.tool_packages.call".to_owned(),
        attempt_ref: "attempt-1".to_owned(),
        idempotency_key: "attempt-idempotency-1".to_owned(),
        effect_receipt_ref: None,
        current_owner_epoch: Some("owner-epoch-1".to_owned()),
        arguments: json!({}),
        execution_id: execution_id.to_owned(),
        generation: 7,
        step_id: "step-1".to_owned(),
        controller_request_sha256: "c".repeat(64),
        timeout_ms: 1000,
        request_sha256: "d".repeat(64),
    }
}

fn adopted(
    host: &PrivateToolHost,
    instance: &str,
    name: &str,
) -> (PrivateToolLoan, NativeRootBinding) {
    let loan = host
        .borrow(caller(instance), declaration(), || Ok(()))
        .expect("borrow");
    host.begin_submission(&loan).expect("submission boundary");
    let root = root(name);
    host.bind_root(&loan, root.clone()).expect("adopted root");
    (loan, root)
}

fn result(call: &PrivateToolCall, value: Value) -> PrivateToolResultSubmission {
    PrivateToolResultSubmission {
        loan_id: call.loan_id.clone(),
        request_id: call.request_id.clone(),
        authority_token: call.authority_token.clone(),
        execution_id: call.request.execution_id.clone(),
        generation: call.request.generation,
        attempt_ref: call.request.attempt_ref.clone(),
        controller_request_sha256: call.request.controller_request_sha256.clone(),
        request_sha256: call.request.request_sha256.clone(),
        result: value,
    }
}

fn uncertain_call(
    host: &PrivateToolHost,
    loan: &PrivateToolLoan,
    root: &NativeRootBinding,
) -> PrivateToolCall {
    let mut call = None;
    assert_eq!(
        host.invoke(
            loan,
            &execution(root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Execute),
            |event| {
                call = Some(event.clone());
                Err("delivery may have reached its writer".to_owned())
            },
        ),
        Err(UNKNOWN)
    );
    call.expect("emitted request retained")
}

#[test]
fn concurrent_roots_with_identical_tool_attempt_names_complete_out_of_order() {
    let host = PrivateToolHost::new();
    let (loan_a, root_a) = adopted(&host, "instance-a", "a");
    let (loan_b, root_b) = adopted(&host, "instance-b", "b");
    let (emitted, received) = mpsc::channel();
    let mut workers = Vec::new();
    for (loan, root, target) in [
        (loan_a.clone(), root_a, "target-a"),
        (loan_b.clone(), root_b, "target-b"),
    ] {
        let host = host.clone();
        let emitted = emitted.clone();
        workers.push(thread::spawn(move || {
            let mut request = request(&root.root_execution_id, PrivateToolOperation::Execute);
            request.arguments = json!({"target": target, "content": target});
            host.invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                request,
                |call| {
                    emitted.send(call.clone()).expect("send exact event");
                    Ok(())
                },
            )
        }));
    }
    drop(emitted);
    let mut calls: Vec<_> = (0..2)
        .map(|_| {
            received
                .recv_timeout(Duration::from_secs(2))
                .expect("two active calls")
        })
        .collect();
    calls.sort_by(|left, right| left.caller.instance_id.cmp(&right.caller.instance_id));
    assert_ne!(calls[0].loan_id, calls[1].loan_id);
    assert_ne!(calls[0].request_id, calls[1].request_id);
    assert_ne!(calls[0].authority_token, calls[1].authority_token);
    for index in [1, 0] {
        let instance = calls[index].caller.instance_id.clone();
        let target = calls[index].request.arguments["target"].clone();
        let value = json!({
            "outcome": {"status": "succeeded"},
            "result": {"target": target, "issues": ["preserved"]},
            "disposition": "validation_failed", "accepted": false,
        });
        assert!(
            host.submit_result(&authority(&instance), result(&calls[index], value))
                .is_ok()
        );
    }
    for (index, worker) in workers.into_iter().enumerate() {
        let response = worker.join().expect("worker").expect("business result");
        assert_eq!(response["state"], "completed");
        assert_eq!(
            response["response"]["result"]["target"],
            format!("target-{}", ["a", "b"][index])
        );
        assert_eq!(response["response"]["disposition"], "validation_failed");
        assert_eq!(response["response"]["accepted"], false);
    }
}

#[test]
fn native_identity_instance_window_and_all_result_correlations_are_required() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let call = uncertain_call(&host, &loan, &root);
    assert!(
        NativeResultAuthority::from_authenticated_window(caller("instance-a"), "detached").is_err()
    );
    for field in ["owner", "workspace", "caller", "instance", "kind"] {
        let mut wrong = caller("instance-a");
        match field {
            "owner" => wrong.owner_person_id = "other-owner".to_owned(),
            "workspace" => wrong.workspace_id = "other-workspace".to_owned(),
            "caller" => wrong.caller_id = "component.other".to_owned(),
            "instance" => wrong.instance_id = "instance-b".to_owned(),
            _ => wrong.caller_kind = PrivateToolCallerKind::Module,
        }
        let wrong =
            NativeResultAuthority::from_authenticated_window(wrong, "main").expect("host scope");
        assert_eq!(
            host.submit_result(&wrong, result(&call, json!({"ok": true}))),
            Err(SCOPE_MISMATCH)
        );
    }
    for field in [
        "loan",
        "request",
        "token",
        "execution",
        "generation",
        "attempt",
        "controller",
        "digest",
    ] {
        let mut wrong = result(&call, json!({"ok": true}));
        match field {
            "loan" => wrong.loan_id = "other-loan".to_owned(),
            "request" => wrong.request_id = "other-request".to_owned(),
            "token" => wrong.authority_token = "wrong-token".to_owned(),
            "execution" => wrong.execution_id = "other-execution".to_owned(),
            "generation" => wrong.generation += 1,
            "attempt" => wrong.attempt_ref = "other-attempt".to_owned(),
            "controller" => wrong.controller_request_sha256 = "e".repeat(64),
            _ => wrong.request_sha256 = "e".repeat(64),
        }
        assert_eq!(
            host.submit_result(&authority("instance-a"), wrong),
            Err(SCOPE_MISMATCH)
        );
    }
    assert!(host.status(&caller("instance-b"), loan.loan_id()).is_err());
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("status")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::OutcomeUnknown
    );
    assert!(
        host.submit_result(
            &authority("instance-a"),
            result(&call, json!({"disposition": "applied"}))
        )
        .is_ok()
    );
}

#[test]
fn timeout_ack_and_emit_failure_remain_unknown_until_a_real_late_result() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let mut execute = request(&root.root_execution_id, PrivateToolOperation::Execute);
    execute.timeout_ms = 1;
    execute.arguments = json!({"payload": "caller-owned pending write"});
    let mut call = None;
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            execute.clone(),
            |event| {
                call = Some(event.clone());
                Ok(()) // Transport/instance-command ACK, not a business completion.
            }
        ),
        Err(UNKNOWN)
    );
    let call = call.expect("request");
    for operation in [PrivateToolOperation::Query, PrivateToolOperation::Reconcile] {
        assert_eq!(
            host.invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                request(&root.root_execution_id, operation),
                |_| panic!("observation must not emit")
            ),
            Err(UNKNOWN)
        );
    }
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            execute,
            |_| panic!("duplicate must not replay")
        ),
        Err(UNKNOWN)
    );
    assert_eq!(
        host.lock().expect("state").loans[loan.loan_id()]
            .attempts
            .values()
            .next()
            .expect("retained call")
            .call
            .request
            .arguments["payload"],
        "caller-owned pending write"
    );
    let business = json!({"outcome": {"status": "succeeded"}, "disposition": "validation_failed", "accepted": false, "issues": [{"code": "caller-rule"}]});
    let submission = result(&call, business.clone());
    assert_eq!(
        host.submit_result(&authority("instance-a"), submission.clone())
            .expect("late real result")
            .duplicate,
        false
    );
    assert_eq!(
        host.submit_result(&authority("instance-a"), submission)
            .expect("same late result")
            .duplicate,
        true
    );
    assert_eq!(
        host.submit_result(
            &authority("instance-a"),
            result(&call, json!({"other": true}))
        ),
        Err(CONFLICT)
    );
    for operation in [PrivateToolOperation::Query, PrivateToolOperation::Reconcile] {
        let response = host
            .invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                request(&root.root_execution_id, operation),
                |_| panic!("no replay"),
            )
            .expect("late readback");
        assert_eq!(response["response"], business);
    }
}

#[test]
fn known_absent_and_unknown_are_distinct_and_observation_cannot_change_arguments() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    for operation in [PrivateToolOperation::Query, PrivateToolOperation::Reconcile] {
        let mut observation = request(&root.root_execution_id, operation);
        assert_eq!(
            host.invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                observation.clone(),
                |_| panic!("not execution")
            )
            .expect("known absent"),
            json!({"state": "absent"})
        );
        observation.arguments = json!({"different_target": "forbidden"});
        assert_eq!(
            host.invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                observation,
                |_| panic!("malformed observation")
            ),
            Err(INVALID)
        );
    }
    let call = uncertain_call(&host, &loan, &root);
    for field in [
        "controller",
        "idempotency",
        "step",
        "package",
        "arguments",
        "digest",
    ] {
        let mut conflicting = call.request.clone();
        match field {
            "controller" => conflicting.controller_request_sha256 = "e".repeat(64),
            "idempotency" => conflicting.idempotency_key = "other-idempotency".to_owned(),
            "step" => conflicting.step_id = "other-step".to_owned(),
            "package" => conflicting.package_version = 2,
            "arguments" => conflicting.arguments = json!({"forged": true}),
            _ => conflicting.request_sha256 = "e".repeat(64),
        }
        assert!(
            host.invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                conflicting,
                |_| panic!("no replay on identity mismatch")
            )
            .is_err()
        );
    }
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("status")
            .attempts
            .len(),
        1
    );
}

#[test]
fn trusted_root_and_child_authority_cannot_be_replaced_with_another_execution() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let child_id = "child-a";
    let request = request(child_id, PrivateToolOperation::Query);
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, child_id),
            request.clone(),
            |_| panic!("absent child must not emit")
        )
        .expect("kernel-proven child"),
        json!({"state": "absent"})
    );
    let wrong_root = super::tests::root("b");
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&wrong_root, child_id),
            request.clone(),
            |_| panic!("wrong root")
        ),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, "child-b"),
            request.clone(),
            |_| panic!("wrong child")
        ),
        Err(SCOPE_MISMATCH)
    );
    let mut wrong = execution(&root, child_id);
    wrong.generation += 1;
    assert_eq!(
        host.invoke(&loan, &wrong, request.clone(), |_| panic!(
            "wrong generation"
        )),
        Err(SCOPE_MISMATCH)
    );
    wrong = execution(&root, child_id);
    wrong.current_owner_epoch = Some("another-owner-epoch".to_owned());
    assert_eq!(
        host.invoke(&loan, &wrong, request, |_| panic!("wrong epoch")),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(host.bind_root(&loan, wrong_root), Err(SCOPE_MISMATCH));
}

#[test]
fn one_root_cancellation_keeps_its_payload_and_does_not_cancel_another_loan() {
    let host = PrivateToolHost::new();
    let (loan_a, root_a) = adopted(&host, "instance-a", "a");
    let (loan_b, root_b) = adopted(&host, "instance-b", "b");
    let call_a = uncertain_call(&host, &loan_a, &root_a);
    host.mark_root_cancelled(&loan_a, &root_a)
        .expect("native cancellation");
    assert_eq!(host.release_unadmitted(&loan_a), Err(LIFECYCLE));
    let mut fresh = request(&root_a.root_execution_id, PrivateToolOperation::Execute);
    fresh.attempt_ref = "attempt-2".to_owned();
    assert_eq!(
        host.invoke(
            &loan_a,
            &execution(&root_a, &root_a.root_execution_id),
            fresh,
            |_| panic!("cancelled root must not issue")
        ),
        Err("llm.workbench.private_tool.root_cancelled")
    );
    assert!(
        host.submit_result(
            &authority("instance-a"),
            result(&call_a, json!({"late": "a"}))
        )
        .is_ok()
    );
    let response = host
        .invoke(
            &loan_b,
            &execution(&root_b, &root_b.root_execution_id),
            request(&root_b.root_execution_id, PrivateToolOperation::Execute),
            |call| {
                host.submit_result(&authority("instance-b"), result(call, json!({"live": "b"})))
                    .expect("synchronous business callback without deadlock");
                Ok(())
            },
        )
        .expect("other root remains active");
    assert_eq!(response["response"], json!({"live": "b"}));
    assert_eq!(
        host.status(&caller("instance-a"), loan_a.loan_id())
            .expect("cancelled status")
            .phase,
        PrivateToolLoanPhase::Cancelled
    );
    assert_eq!(
        host.status(&caller("instance-b"), loan_b.loan_id())
            .expect("active status")
            .phase,
        PrivateToolLoanPhase::Active
    );
}

#[test]
fn submission_unknown_is_not_unadmitted_and_only_exact_retirement_releases() {
    let host = PrivateToolHost::new();
    let releases = Arc::new(AtomicUsize::new(0));
    let release_count = Arc::clone(&releases);
    let loan = host
        .borrow(caller("instance-a"), declaration(), move || {
            release_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("borrow");
    host.begin_submission(&loan).expect("sent before response");
    assert_eq!(host.release_unadmitted(&loan), Err(LIFECYCLE));
    let root = root("a");
    host.bind_root(&loan, root.clone())
        .expect("adoption may precede submit response");
    assert_eq!(host.reject_unadmitted(&loan), Err(LIFECYCLE));
    assert_eq!(
        host.retire_root(&loan, &super::tests::root("b")),
        Err(SCOPE_MISMATCH)
    );
    let call = uncertain_call(&host, &loan, &root);
    host.mark_root_cancelled(&loan, &root)
        .expect("cancel is not retirement");
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    host.retire_root(&loan, &root)
        .expect("actual native retirement");
    host.retire_root(&loan, &root)
        .expect("idempotent retirement");
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    let status = host
        .status(&caller("instance-a"), loan.loan_id())
        .expect("released tombstone");
    assert_eq!(status.phase, PrivateToolLoanPhase::Released);
    assert!(status.attempts.is_empty());
    assert_eq!(
        host.submit_result(
            &authority("instance-a"),
            result(&call, json!({"too": "late"}))
        ),
        Err(RELEASED)
    );
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Query),
            |_| panic!("released")
        ),
        Err(RELEASED)
    );
}

#[test]
fn failed_cleanup_retains_responsibility_and_can_retry_without_holding_state_lock() {
    let host = PrivateToolHost::new();
    let count = Arc::new(AtomicUsize::new(0));
    let count_in_release = Arc::clone(&count);
    let host_in_release = host.clone();
    let loan = host
        .borrow(caller("instance-a"), declaration(), move || {
            let _guard = host_in_release
                .lock()
                .expect("release port is outside broker mutex");
            if count_in_release.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err("cleanup unconfirmed".to_owned());
            }
            Ok(())
        })
        .expect("borrow");
    host.begin_submission(&loan).expect("submit");
    let root = root("a");
    host.bind_root(&loan, root.clone()).expect("adopt");
    uncertain_call(&host, &loan, &root);
    assert_eq!(
        host.retire_root(&loan, &root),
        Err("llm.workbench.private_tool.release_unconfirmed")
    );
    let status = host
        .status(&caller("instance-a"), loan.loan_id())
        .expect("failed cleanup status");
    assert_eq!(status.phase, PrivateToolLoanPhase::ReleaseFailed);
    assert_eq!(status.attempts.len(), 1);
    assert_eq!(host.release_unadmitted(&loan), Err(LIFECYCLE));
    host.retire_root(&loan, &root)
        .expect("retry only original retirement cleanup");
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(
        host.lock().expect("state").loans[loan.loan_id()]
            .release
            .is_none()
    );
}

#[test]
fn retirement_during_emit_does_not_revoke_a_still_dispatching_loan() {
    let host = PrivateToolHost::new();
    let releases = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&releases);
    let loan = host
        .borrow(caller("instance-a"), declaration(), move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("borrow");
    host.begin_submission(&loan).expect("submit");
    let root = root("a");
    host.bind_root(&loan, root.clone()).expect("adopt");
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Execute),
            |_| {
                assert_eq!(
                    host.retire_root(&loan, &root),
                    Err("llm.workbench.private_tool.release_unconfirmed")
                );
                assert_eq!(releases.load(Ordering::SeqCst), 0);
                Ok(())
            }
        ),
        Err(UNKNOWN)
    );
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("held pending responsibility")
            .attempts
            .len(),
        1
    );
    host.retire_root(&loan, &root)
        .expect("dispatch is settled before cleanup");
    assert_eq!(releases.load(Ordering::SeqCst), 1);
}

#[test]
fn unadopted_duplicates_and_original_legacy_envelope_remain_separate() {
    let host = PrivateToolHost::new();
    let mut slash_port = declaration();
    slash_port.task_port_ref = "component.test/task-port".to_owned();
    slash_port
        .validate()
        .expect("standard Task reference permits slash");
    slash_port.caller_idempotency_key = "not visible ASCII".to_owned();
    assert_eq!(slash_port.validate(), Err(INVALID));
    let (adopted, _) = adopted(&host, "instance-a", "a");
    let duplicate = host
        .borrow(caller("instance-a"), declaration(), || Ok(()))
        .expect("separate unadopted duplicate");
    assert_ne!(adopted.loan_id(), duplicate.loan_id());
    host.release_unadmitted(&duplicate)
        .expect("duplicate release");
    assert_eq!(
        host.status(&caller("instance-a"), adopted.loan_id())
            .expect("original still active")
            .phase,
        PrivateToolLoanPhase::Active
    );
    let rejected = host
        .borrow(caller("instance-a"), declaration(), || Ok(()))
        .expect("submission");
    host.begin_submission(&rejected).expect("begun");
    host.reject_unadmitted(&rejected)
        .expect("native positive rejection proof");
    let mut legacy = request("execution-legacy", PrivateToolOperation::Execute);
    legacy.current_owner_epoch = None;
    legacy.effect_receipt_ref = Some("legacy-effect-receipt".to_owned());
    legacy.validate().expect("original legacy execute shape");
    assert!(
        serde_json::to_value(&legacy)
            .expect("serialize")
            .get("current_owner_epoch")
            .is_none()
    );
    legacy.operation = PrivateToolOperation::Query;
    assert_eq!(legacy.validate(), Err(INVALID));
    legacy.effect_receipt_ref = None;
    legacy
        .validate()
        .expect("legacy observation has no effect receipt");
    legacy.idempotency_key = "\u{03bb}".repeat(200);
    legacy
        .validate()
        .expect("generic transport key uses character length without extra policy");
    let mut unsupported = serde_json::to_value(legacy).expect("original request");
    unsupported["business_identity"] = json!({"owner": "forged"});
    assert!(serde_json::from_value::<GenericTransportRequest>(unsupported).is_err());
}

#[test]
fn oversize_results_and_panicking_ports_do_not_invent_success_or_lose_pending_payloads() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let mut call = None;
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Execute),
            |event| {
                call = Some(event.clone());
                panic!("host transport panic");
            }
        ),
        Err(UNKNOWN)
    );
    let call = call.expect("retained issued call");
    assert_eq!(
        host.submit_result(
            &authority("instance-a"),
            result(&call, json!("x".repeat(16_385)))
        ),
        Err("llm.workbench.private_tool.result_too_large")
    );
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("still held")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::OutcomeUnknown
    );
    let panicking = host
        .borrow(caller("instance-b"), declaration(), || {
            panic!("cleanup panic")
        })
        .expect("borrow");
    assert_eq!(
        host.release_unadmitted(&panicking),
        Err("llm.workbench.private_tool.release_unconfirmed")
    );
    assert_eq!(
        host.status(&caller("instance-b"), panicking.loan_id())
            .expect("retryable failed cleanup")
            .phase,
        PrivateToolLoanPhase::ReleaseFailed
    );
}

fn common_host_result(name: &str) -> Value {
    let fixtures: Value = serde_json::from_str(include_str!("host_result_fixtures.json")).expect(
        "fixtures generated and validated by the original Python HostResult/backend contracts",
    );
    fixtures.get(name).expect("common receipt case").clone()
}

#[test]
fn resource_proof_is_native_call_bound_and_rechecked_before_a_write() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "resource-proof");
    let mut issued = None;
    host.invoke(
        &loan,
        &execution(&root, &root.root_execution_id),
        request(&root.root_execution_id, PrivateToolOperation::Execute),
        |call| {
            let value = serde_json::to_value(call).expect("native call");
            assert!(
                host.authorize_resource_access(
                    &authority("instance-b"),
                    &value,
                    PrivateToolResourceAccessKind::Write
                )
                .is_err()
            );
            let mut forged = value.clone();
            forged["request"]["current_owner_epoch"] = json!("successor-epoch");
            assert!(
                host.authorize_resource_access(
                    &authority("instance-a"),
                    &forged,
                    PrivateToolResourceAccessKind::Write
                )
                .is_err()
            );
            let proof = host
                .authorize_resource_access(
                    &authority("instance-a"),
                    &value,
                    PrivateToolResourceAccessKind::Write,
                )
                .expect("original pending write");
            assert!(proof.matches(loan.loan_id(), &caller("instance-a")));
            assert!(!proof.matches(loan.loan_id(), &caller("instance-b")));
            assert_eq!(proof.kind(), PrivateToolResourceAccessKind::Write);
            assert!(
                PrivateToolHost::new()
                    .with_resource_access(&proof, || Ok(()))
                    .is_err()
            );
            host.with_resource_access(&proof, || {
                assert!(
                    host.status(&caller("instance-a"), loan.loan_id()).is_ok(),
                    "the broker lock must not be held across native work"
                );
                Ok(())
            })
            .expect("resource operation");
            host.submit_result(
                &authority("instance-a"),
                result(call, common_host_result("resolved")),
            )
            .expect("actual common receipt");
            assert!(
                host.with_resource_access::<()>(&proof, || panic!(
                    "completed is not a fresh write"
                ))
                .is_err()
            );
            issued = Some(proof);
            Ok(())
        },
    )
    .expect("original tool completed");
    host.retire_root(&loan, &root)
        .expect("original root retirement");
    assert!(
        host.with_resource_access::<()>(&issued.expect("native proof"), || panic!(
            "retired tools cannot acquire resources"
        ))
        .is_err()
    );
}

#[test]
fn resource_unknown_and_cancelled_attempts_allow_only_original_read_reconciliation() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "resource-unknown");
    let mut write = None;
    let mut call = None;
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Execute),
            |event| {
                write = Some(
                    host.authorize_resource_access(
                        &authority("instance-a"),
                        &serde_json::to_value(event).expect("call"),
                        PrivateToolResourceAccessKind::Write,
                    )
                    .expect("pending original write seal"),
                );
                call = Some(event.clone());
                Err("delivery uncertain".to_owned())
            }
        ),
        Err(UNKNOWN)
    );
    let call = call.expect("original event retained");
    let value = serde_json::to_value(&call).expect("call");
    assert!(
        host.with_resource_access::<()>(&write.expect("old seal"), || panic!(
            "Unknown must not start another write"
        ))
        .is_err()
    );
    let read = host
        .authorize_resource_access(
            &authority("instance-a"),
            &value,
            PrivateToolResourceAccessKind::Read,
        )
        .expect("original read reconciliation");
    host.with_resource_access(&read, || Ok(()))
        .expect("read only");
    host.mark_root_cancelled(&loan, &root)
        .expect("original cancellation");
    assert!(
        host.authorize_resource_access(
            &authority("instance-a"),
            &value,
            PrivateToolResourceAccessKind::Write
        )
        .is_err()
    );
    host.with_resource_access(&read, || Ok(()))
        .expect("cancel does not lose prior read responsibility");
    host.submit_result(
        &authority("instance-a"),
        result(&call, common_host_result("resolved")),
    )
    .expect("original late receipt still settles");
    host.retire_root(&loan, &root).expect("actual retirement");
    assert!(
        host.with_resource_access::<()>(&read, || panic!("retired read seal"))
            .is_err()
    );
}

#[test]
fn resource_operation_failure_and_panic_do_not_leak_the_per_loan_lease() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "resource-drop");
    host.invoke(
        &loan,
        &execution(&root, &root.root_execution_id),
        request(&root.root_execution_id, PrivateToolOperation::Execute),
        |call| {
            let proof = host
                .authorize_resource_access(
                    &authority("instance-a"),
                    &serde_json::to_value(call).expect("call"),
                    PrivateToolResourceAccessKind::Write,
                )
                .expect("native seal");
            assert_eq!(
                host.with_resource_access(&proof, || Err::<(), _>("native-operation-failed")),
                Err("native-operation-failed")
            );
            let panic = catch_unwind(AssertUnwindSafe(|| {
                host.with_resource_access(&proof, || -> Result<(), &'static str> {
                    panic!("simulated bounded native operation panic")
                })
            }));
            assert!(panic.is_err());
            assert_eq!(
                host.lock()
                    .expect("broker")
                    .loans
                    .get(loan.loan_id())
                    .expect("loan retained")
                    .active_resource_leases,
                0
            );
            host.submit_result(
                &authority("instance-a"),
                result(call, common_host_result("resolved")),
            )
            .expect("real receipt");
            Ok(())
        },
    )
    .expect("original tool completed");
    host.retire_root(&loan, &root)
        .expect("no leaked operation lease");
}

#[test]
fn resource_retirement_seals_new_io_but_keeps_old_receipts_until_the_exact_retry() {
    let host = PrivateToolHost::new();
    let released = Arc::new(AtomicUsize::new(0));
    let release_count = Arc::clone(&released);
    let loan = host
        .borrow(caller("instance-a"), declaration(), move || {
            release_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("borrow original resources");
    host.begin_submission(&loan).expect("submit");
    let root = root("resource-interleave");
    host.bind_root(&loan, root.clone())
        .expect("bind original root");
    let (other, other_root) = adopted(&host, "instance-b", "unrelated-root");
    host.invoke(
        &loan,
        &execution(&root, &root.root_execution_id),
        request(&root.root_execution_id, PrivateToolOperation::Execute),
        |call| {
            let full_call = serde_json::to_value(call).expect("full original event");
            let proof = host
                .authorize_resource_access(
                    &authority("instance-a"),
                    &full_call,
                    PrivateToolResourceAccessKind::Write,
                )
                .expect("native pending seal");
            let (entered, entered_rx) = mpsc::channel();
            let (finish, wait) = mpsc::channel();
            let worker_host = host.clone();
            let io = thread::spawn(move || {
                worker_host.with_resource_access(&proof, || {
                    entered.send(()).expect("entered original IO");
                    wait.recv_timeout(Duration::from_secs(5))
                        .expect("allow original commit");
                    Ok("actual-operation-completed")
                })
            });
            entered_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("resource lease acquired");
            assert_eq!(
                host.retire_root(&loan, &root),
                Err("llm.workbench.private_tool.resource_operations_pending")
            );
            assert!(host.resource_retirement_pending(&loan));
            assert_eq!(released.load(Ordering::SeqCst), 0);
            assert!(
                host.authorize_resource_access(
                    &authority("instance-a"),
                    &full_call,
                    PrivateToolResourceAccessKind::Read
                )
                .is_err(),
                "retirement cannot start fresh execution IO"
            );
            host.invoke(
                &other,
                &execution(&other_root, &other_root.root_execution_id),
                request(&other_root.root_execution_id, PrivateToolOperation::Execute),
                |other_call| {
                    host.submit_result(
                        &authority("instance-b"),
                        result(other_call, json!({"other": true})),
                    )
                    .expect("another loan is not blocked by this IO");
                    Ok(())
                },
            )
            .expect("unrelated parent completed");
            // Native IO/measurement may settle after retirement was requested.
            // Keep the exact original authority, without reopening Execute.
            host.claim_call(&authority("instance-a"), &full_call)
                .expect("original result claim");
            host.submit_result(
                &authority("instance-a"),
                result(call, common_host_result("unknown")),
            )
            .expect("original Unknown responsibility retained");
            finish.send(()).expect("finish accepted native IO");
            assert_eq!(
                io.join().expect("native IO worker"),
                Ok("actual-operation-completed")
            );
            host.submit_result(
                &authority("instance-a"),
                result(call, common_host_result("resolved")),
            )
            .expect("same-token late effect and measurement settle");
            Ok(())
        },
    )
    .expect("original receipt delivered");
    assert_eq!(
        released.load(Ordering::SeqCst),
        0,
        "IO completion alone is not a retirement proof"
    );
    assert!(host.retire_root(&loan, &other_root).is_err());
    host.retire_root(&loan, &root)
        .expect("original exact retirement retry");
    host.retire_root(&loan, &root)
        .expect("idempotent original retry");
    assert_eq!(released.load(Ordering::SeqCst), 1);
    assert!(!host.resource_retirement_pending(&loan));
    host.retire_root(&other, &other_root)
        .expect("separate loan retirement");
}

#[test]
fn accepted_child_cancellation_fences_only_its_original_subtree_and_not_a_sibling_parent() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "child-cancellation");
    let (other, other_root) = adopted(&host, "instance-b", "other-parent");
    let child = "child-to-cancel";
    let mut original = None;
    host.invoke(
        &loan,
        &execution(&root, child),
        request(child, PrivateToolOperation::Execute),
        |call| {
            original = Some(call.clone());
            host.mark_executions_cancelled(
                &loan,
                &root,
                &[child.to_owned(), "grandchild-to-cancel".to_owned()],
            )
            .expect("trusted original child cancellation");
            Ok(())
        },
    )
    .expect_err("cancelled unresolved call remains Unknown");
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .unwrap()
            .phase,
        PrivateToolLoanPhase::Active
    );
    assert!(
        host.invoke(
            &loan,
            &execution(&root, "grandchild-to-cancel"),
            request("grandchild-to-cancel", PrivateToolOperation::Execute),
            |_| panic!("cancelled subtree Execute")
        )
        .is_err()
    );
    for (target_loan, target_root, instance, target) in [
        (&loan, &root, "instance-a", "sibling-child"),
        (&other, &other_root, "instance-b", "unrelated-parent-child"),
    ] {
        host.invoke(
            target_loan,
            &execution(target_root, target),
            request(target, PrivateToolOperation::Execute),
            |call| {
                host.submit_result(&authority(instance), result(call, json!({"sibling":true})))
                    .unwrap();
                Ok(())
            },
        )
        .expect("other work not cancelled");
    }
    let call = original.unwrap();
    host.submit_result(
        &authority("instance-a"),
        result(&call, common_host_result("resolved")),
    )
    .expect("original late receipt survives cancellation");
    assert!(
        host.mark_executions_cancelled(&loan, &other_root, &[child.to_owned()])
            .is_err()
    );
    assert!(
        host.mark_executions_cancelled(&loan, &root, &[root.root_execution_id.clone()])
            .is_err()
    );
    host.retire_root(&loan, &root).unwrap();
    host.retire_root(&other, &other_root).unwrap();
}

#[test]
fn p1_common_unknown_business_then_measurement_settles_under_the_original_token() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let unknown = common_host_result("unknown");
    let partial = common_host_result("business_known_measurement_pending");
    let settled = common_host_result("resolved");
    let mut original = None;
    let response = host
        .invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Execute),
            |call| {
                original = Some(call.clone());
                host.submit_result(&authority("instance-a"), result(call, unknown.clone()))
                    .expect("real full Unknown receipt");
                Ok(())
            },
        )
        .expect("Unknown evidence is returned, not fabricated as resolved");
    let call = original.expect("original execute authority");
    assert_eq!(response["response"], unknown);
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("retained liability")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::OutcomeUnknown
    );
    for operation in [PrivateToolOperation::Query, PrivateToolOperation::Reconcile] {
        assert_eq!(
            host.invoke(
                &loan,
                &execution(&root, &root.root_execution_id),
                request(&root.root_execution_id, operation),
                |_| panic!("observation cannot Execute")
            )
            .expect("cached Unknown evidence")["response"],
            unknown
        );
    }
    assert!(
        !host
            .submit_result(&authority("instance-a"), result(&call, partial.clone()))
            .expect("business converged, measurement still pending")
            .duplicate
    );
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("measurement responsibility retained")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::OutcomeUnknown
    );
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, unknown)),
        Err(CONFLICT)
    );
    let mut changed_business = partial;
    changed_business["result"]["target"] = json!("different-caller-target");
    changed_business["cumulative_usage"]["database_write_bytes"] =
        json!({"state": "known", "value": 4});
    changed_business["measurement_responsibility_receipt_ref"] = Value::Null;
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, changed_business)),
        Err(CONFLICT)
    );
    assert!(
        !host
            .submit_result(&authority("instance-a"), result(&call, settled.clone()))
            .expect("same business, original measurement responsibility settled")
            .duplicate
    );
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("settled status")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::Completed
    );
    assert!(
        host.submit_result(&authority("instance-a"), result(&call, settled.clone()))
            .expect("exact repeat is idempotent")
            .duplicate
    );
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Reconcile),
            |_| panic!("settlement must not re-execute")
        )
        .expect("final readback")["response"],
        settled
    );
    let mut terminal_change = settled;
    terminal_change["result"]["accepted"] = json!(false);
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, terminal_change)),
        Err(CONFLICT)
    );
}

#[test]
fn p1_partial_measurement_receipts_cannot_arrive_backwards_or_replace_authority() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let call = uncertain_call(&host, &loan, &root);
    host.submit_result(
        &authority("instance-a"),
        result(&call, common_host_result("unknown")),
    )
    .expect("original Unknown");
    let earlier = common_host_result("business_known_measurement_pending");
    host.submit_result(&authority("instance-a"), result(&call, earlier.clone()))
        .expect("first partial receipt");
    let mut later = earlier.clone();
    later["cumulative_usage"]["active_time_ms"]["value"] = json!(2);
    host.submit_result(&authority("instance-a"), result(&call, later.clone()))
        .expect("original cumulative known evidence may advance while unresolved");
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, earlier.clone())),
        Err(CONFLICT)
    );
    let mut regressed = later.clone();
    regressed["cumulative_usage"]["active_time_ms"] = json!({"state": "unknown", "value": null});
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, regressed)),
        Err(CONFLICT)
    );
    let mut new_owner = later.clone();
    new_owner["measurement_responsibility_receipt_ref"] = json!("different-responsibility-owner");
    new_owner["cumulative_usage"]["wall_time_ms"]["value"] = json!(6);
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, new_owner)),
        Err(CONFLICT)
    );
    let mut new_authority = later.clone();
    new_authority["measurement_provenance"][0]["authority_ref"] =
        json!("host:other-tool-authority");
    new_authority["cumulative_usage"]["wall_time_ms"]["value"] = json!(6);
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, new_authority)),
        Err(CONFLICT)
    );
    let mut settled = common_host_result("resolved");
    settled["cumulative_usage"]["active_time_ms"]["value"] = json!(2);
    host.submit_result(&authority("instance-a"), result(&call, settled.clone()))
        .expect("no known measurement regressed");
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, later)),
        Err(CONFLICT)
    );
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Query),
            |_| panic!("read only")
        )
        .expect("retained final receipt")["response"],
        settled
    );
}

#[test]
fn p1_two_unresolved_roots_settle_out_of_order_without_borrowing_each_others_tokens() {
    let host = PrivateToolHost::new();
    let (loan_a, root_a) = adopted(&host, "instance-a", "a");
    let (loan_b, root_b) = adopted(&host, "instance-b", "b");
    let call_a = uncertain_call(&host, &loan_a, &root_a);
    let call_b = uncertain_call(&host, &loan_b, &root_b);
    for (call, instance) in [(&call_a, "instance-a"), (&call_b, "instance-b")] {
        host.submit_result(
            &authority(instance),
            result(call, common_host_result("unknown")),
        )
        .expect("bound Unknown receipt");
    }
    let mut forged = result(&call_a, common_host_result("resolved"));
    forged.authority_token = call_b.authority_token.clone();
    assert_eq!(
        host.submit_result(&authority("instance-a"), forged),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(
        host.submit_result(
            &authority("instance-b"),
            result(&call_a, common_host_result("resolved"))
        ),
        Err(SCOPE_MISMATCH)
    );
    host.submit_result(
        &authority("instance-b"),
        result(&call_b, common_host_result("resolved")),
    )
    .expect("root B settles first");
    host.submit_result(
        &authority("instance-a"),
        result(
            &call_a,
            common_host_result("business_known_measurement_pending"),
        ),
    )
    .expect("root A retains measurement responsibility");
    assert_eq!(
        host.status(&caller("instance-a"), loan_a.loan_id())
            .expect("A phase")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::OutcomeUnknown
    );
    assert_eq!(
        host.status(&caller("instance-b"), loan_b.loan_id())
            .expect("B phase")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::Completed
    );
    assert_eq!(
        host.submit_result(
            &authority("instance-b"),
            result(&call_b, common_host_result("unknown"))
        ),
        Err(CONFLICT)
    );
    host.submit_result(
        &authority("instance-a"),
        result(&call_a, common_host_result("resolved")),
    )
    .expect("root A settles independently");
}

#[test]
fn p1_provider_telemetry_does_not_hold_liability_and_opaque_json_stays_immutable() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let call = uncertain_call(&host, &loan, &root);
    host.submit_result(
        &authority("instance-a"),
        result(&call, json!({"status": "outcome_unknown"})),
    )
    .expect_err("partial HostResult must not poison the cache");
    let mut provider_only = common_host_result("provider_unknown_only");
    provider_only["cumulative_usage"]["model_cost_microunits"]["state"] = json!("unreported");
    host.submit_result(
        &authority("instance-a"),
        result(&call, provider_only.clone()),
    )
    .expect("original provider unknown/unreported is not framework liability");
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("provider telemetry is not pending budget")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::Completed
    );
    assert_eq!(
        host.submit_result(
            &authority("instance-a"),
            result(&call, common_host_result("resolved"))
        ),
        Err(CONFLICT)
    );
    let (opaque_loan, opaque_root) = adopted(&host, "instance-b", "b");
    let opaque_call = uncertain_call(&host, &opaque_loan, &opaque_root);
    let opaque = json!({"disposition": "validation_failed", "accepted": false, "issues": ["original business JSON"]});
    host.submit_result(
        &authority("instance-b"),
        result(&opaque_call, opaque.clone()),
    )
    .expect("existing opaque JSON contract");
    assert!(
        host.submit_result(&authority("instance-b"), result(&opaque_call, opaque))
            .expect("opaque exact repeat")
            .duplicate
    );
    assert_eq!(
        host.submit_result(
            &authority("instance-b"),
            result(&opaque_call, common_host_result("resolved"))
        ),
        Err(CONFLICT)
    );
}

#[test]
fn p1_claim_requires_the_exact_native_call_and_does_not_authorize_event_replay() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let call = uncertain_call(&host, &loan, &root);
    let authentic = serde_json::to_value(&call).expect("original full emitted event");
    let before = serde_json::to_value(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("before claim"),
    )
    .expect("status JSON");
    assert_eq!(
        host.claim_call(&authority("instance-a"), &authentic),
        Ok(PrivateToolCallClaimReceipt { authorized: true })
    );
    assert_eq!(
        host.claim_call(&authority("instance-b"), &authentic),
        Err(SCOPE_MISMATCH)
    );
    for path in [
        vec!["authority_token"],
        vec!["request_id"],
        vec!["loan_id"],
        vec!["caller", "owner_person_id"],
        vec!["caller", "workspace_id"],
        vec!["caller", "caller_id"],
        vec!["caller", "instance_id"],
        vec!["root", "root_execution_id"],
        vec!["root", "parent_request_id"],
        vec!["root", "public_execution_ref"],
        vec!["root", "external_task_ref"],
        vec!["declaration", "declaration_sha256"],
        vec!["request", "request_sha256"],
        vec!["request", "controller_request_sha256"],
        vec!["request", "current_owner_epoch"],
        vec!["request", "arguments"],
    ] {
        let mut forged = authentic.clone();
        let mut field = &mut forged;
        for name in path {
            field = &mut field[name];
        }
        *field = json!("forged event value");
        assert_eq!(
            host.claim_call(&authority("instance-a"), &forged),
            Err(SCOPE_MISMATCH)
        );
    }
    let mut extra = authentic.clone();
    extra["native_authorized"] = json!(true);
    assert_eq!(
        host.claim_call(&authority("instance-a"), &extra),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(
        serde_json::to_value(
            host.status(&caller("instance-a"), loan.loan_id())
                .expect("after claim")
        )
        .expect("status JSON"),
        before
    );
    host.submit_result(
        &authority("instance-a"),
        result(&call, common_host_result("resolved")),
    )
    .expect("real result");
    assert!(
        host.claim_call(&authority("instance-a"), &authentic)
            .is_ok()
    );
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .expect("claim did not reopen execution")
            .attempts[0]
            .phase,
        PrivateToolAttemptPhase::Completed
    );
    host.retire_root(&loan, &root).expect("native retirement");
    assert_eq!(
        host.claim_call(&authority("instance-a"), &authentic),
        Err(RELEASED)
    );
}

#[test]
fn p1_compat_limit_bounds_common_business_bytes_not_its_large_measurement_envelope() {
    let host = PrivateToolHost::new();
    let mut bounded = declaration();
    bounded.bindings[0].max_result_bytes = 5;
    let loan = host
        .borrow(caller("instance-a"), bounded.clone(), || Ok(()))
        .expect("small original business limit");
    host.begin_submission(&loan).expect("submit");
    let root = root("a");
    host.bind_root(&loan, root.clone()).expect("adopt");
    let call = uncertain_call(&host, &loan, &root);
    let mut receipt = common_host_result("resolved");
    receipt["result"] = json!("abc");
    receipt["error"] = json!({
        "code": "caller.receipt_detail", "message": "Retained original detail.",
        "retryable": false, "details": {"measurement_evidence": "x".repeat(8192)},
    });
    assert_eq!(
        serde_json::to_vec(&receipt["result"])
            .expect("canonical compact business JSON")
            .len(),
        5
    );
    assert!(
        serde_json::to_vec(&receipt)
            .expect("full measurement receipt")
            .len()
            > 8192
    );
    let mut over = receipt.clone();
    over["result"] = json!("abcd");
    assert_eq!(
        host.submit_result(&authority("instance-a"), result(&call, over)),
        Err("llm.workbench.private_tool.result_too_large")
    );
    host.submit_result(&authority("instance-a"), result(&call, receipt.clone()))
        .expect("exact business boundary with larger proof envelope");
    assert!(
        host.submit_result(&authority("instance-a"), result(&call, receipt.clone()))
            .expect("exact bounded duplicate")
            .duplicate
    );
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            request(&root.root_execution_id, PrivateToolOperation::Query),
            |_| panic!("read only")
        )
        .expect("full envelope retained losslessly")["response"],
        receipt
    );

    let opaque = host
        .borrow(caller("instance-b"), bounded, || Ok(()))
        .expect("opaque limit unchanged");
    host.begin_submission(&opaque).expect("opaque submit");
    let opaque_root = super::tests::root("b");
    host.bind_root(&opaque, opaque_root.clone())
        .expect("opaque adopt");
    let opaque_call = uncertain_call(&host, &opaque, &opaque_root);
    assert_eq!(
        host.submit_result(
            &authority("instance-b"),
            result(&opaque_call, json!("abcd"))
        ),
        Err("llm.workbench.private_tool.result_too_large")
    );
    host.submit_result(&authority("instance-b"), result(&opaque_call, json!("abc")))
        .expect("opaque whole-JSON exact boundary");
}

#[test]
fn p1_compat_claim_json_numbers_only_match_exact_js_safe_values() {
    let host = PrivateToolHost::new();
    let (loan, root) = adopted(&host, "instance-a", "a");
    let mut original = None;
    let mut execute = request(&root.root_execution_id, PrivateToolOperation::Execute);
    execute.arguments =
        json!({"positive": 3.0, "negative": -3.0, "fraction": 0.25, "ordered": [1, 2]});
    assert_eq!(
        host.invoke(
            &loan,
            &execution(&root, &root.root_execution_id),
            execute,
            |event| {
                original = Some(event.clone());
                Err("unconfirmed event delivery".to_owned())
            }
        ),
        Err(UNKNOWN)
    );
    let mut js_roundtrip = serde_json::to_value(original.expect("native event")).expect("JSON");
    js_roundtrip["request"]["arguments"]["positive"] = json!(3);
    js_roundtrip["request"]["arguments"]["negative"] = json!(-3);
    assert!(
        host.claim_call(&authority("instance-a"), &js_roundtrip)
            .is_ok()
    );
    for (field, changed) in [
        ("positive", json!(4)),
        ("negative", json!(3)),
        ("fraction", json!(0.25000000000000006)),
        ("ordered", json!([2, 1])),
    ] {
        let mut changed_call = js_roundtrip.clone();
        changed_call["request"]["arguments"][field] = changed;
        assert_eq!(
            host.claim_call(&authority("instance-a"), &changed_call),
            Err(SCOPE_MISMATCH)
        );
    }
    let mut added_key = js_roundtrip.clone();
    added_key["request"]["arguments"]["extra"] = json!(1);
    assert_eq!(
        host.claim_call(&authority("instance-a"), &added_key),
        Err(SCOPE_MISMATCH)
    );
    let mut changed_token = js_roundtrip.clone();
    changed_token["authority_token"] = json!("different-token");
    assert_eq!(
        host.claim_call(&authority("instance-a"), &changed_token),
        Err(SCOPE_MISMATCH)
    );
    assert!(same_claim_json(
        &json!(9_007_199_254_740_991_u64),
        &json!(9_007_199_254_740_991.0)
    ));
    assert!(same_claim_json(
        &json!(-9_007_199_254_740_991_i64),
        &json!(-9_007_199_254_740_991.0)
    ));
    assert!(!same_claim_json(
        &json!(9_007_199_254_740_992_u64),
        &json!(9_007_199_254_740_992.0)
    ));
    assert!(!same_claim_json(
        &json!(9_007_199_254_740_993_u64),
        &json!(9_007_199_254_740_992.0)
    ));
    assert!(!same_claim_json(
        &json!(-9_007_199_254_740_992_i64),
        &json!(-9_007_199_254_740_992.0)
    ));
    assert!(!same_claim_json(&json!(3), &json!(3.0000000000000004)));
    assert!(!same_claim_json(&json!(3), &json!("3")));
    assert!(same_claim_json(&json!(-0.0), &json!(0)));
}
