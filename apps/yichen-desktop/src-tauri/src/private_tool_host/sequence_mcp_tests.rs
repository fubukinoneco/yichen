use super::*;

fn resource_digest() -> String {
    "e".repeat(64)
}

fn installed_binding() -> PrivateToolBinding {
    let mut original = declaration();
    let mut binding = original.bindings.remove(0);
    binding.handler_ref = "sequence.fixture.execute".to_owned();
    binding.host_operation = "sequence.mcp.execute".to_owned();
    binding
}

fn native_declaration() -> PrivateToolDeclaration {
    let mut original = declaration();
    original.bindings.push(installed_binding());
    original
}

fn native_request(execution_id: &str, operation: PrivateToolOperation) -> GenericTransportRequest {
    let execute = operation == PrivateToolOperation::Execute;
    let mut original = request(execution_id, operation);
    let binding = installed_binding();
    original.package_id = binding.package_id;
    original.package_version = binding.package_version;
    original.package_digest = binding.package_digest;
    original.handler_ref = binding.handler_ref;
    original.host_operation = binding.host_operation;
    original.timeout_ms = 60_000;
    if execute {
        original.arguments = json!({"fixture_input": "original"});
    }
    original
}

fn native_adopted(host: &PrivateToolHost, name: &str) -> (
    crate::llm_workbench::NativeSessionFixture, PrivateToolLoan, NativeRootBinding,
) {
    let (session, loan) = session_loan(host);
    host.bind_installed_native_sequence_mcp(
        &loan, &caller("instance-a"), &installed_binding(), &resource_digest(),
    ).expect("freeze installed fixture binding");
    host.begin_submission(&loan).expect("original submission");
    let root = root(name);
    host.bind_root(&loan, root.clone()).expect("original root");
    (session, loan, root)
}

#[cfg(windows)]
fn session_loan(host: &PrivateToolHost) -> (crate::llm_workbench::NativeSessionFixture, PrivateToolLoan) {
    let identity = crate::component_user_data::loan::tests::NativeFixture::new();
    let fixture = crate::llm_workbench::NativeSessionFixture::start(&identity.scope);
    let loan = host.borrow_with_session(
        caller("instance-a"), native_declaration(), Some(fixture.session()), || Ok(()),
    ).expect("borrow");
    (fixture, loan)
}

#[test]
fn frozen_binding_requires_exact_caller_declaration_and_independent_lower_hex_digest() {
    let host = PrivateToolHost::new();
    let loan_without_session = host.borrow(caller("instance-a"), native_declaration(), || Ok(())).expect("legacy borrow");
    assert_eq!(host.bind_installed_native_sequence_mcp(
        &loan_without_session, &caller("instance-a"), &installed_binding(), &resource_digest(),
    ), Err(SCOPE_MISMATCH));
    let (_session, loan) = session_loan(&host);
    for digest in [String::new(), "E".repeat(64)] {
        assert_eq!(host.bind_installed_native_sequence_mcp(
            &loan, &caller("instance-a"), &installed_binding(), &digest,
        ), Err(INVALID));
    }
    assert_eq!(host.bind_installed_native_sequence_mcp(
        &loan, &caller("other-instance"), &installed_binding(), &resource_digest(),
    ), Err(SCOPE_MISMATCH));
    let mut substituted = installed_binding();
    substituted.package_version += 1;
    assert_eq!(host.bind_installed_native_sequence_mcp(
        &loan, &caller("instance-a"), &substituted, &resource_digest(),
    ), Err(SCOPE_MISMATCH));
    host.bind_installed_native_sequence_mcp(
        &loan, &caller("instance-a"), &installed_binding(), &resource_digest(),
    ).expect("installed exact binding");
    assert_eq!(host.bind_installed_native_sequence_mcp(
        &loan, &caller("instance-a"), &installed_binding(), &"f".repeat(64),
    ), Err(CONFLICT));
    host.begin_submission(&loan).expect("submission");
    host.bind_root(&loan, root("frozen")).expect("adoption");
    assert_eq!(host.bind_installed_native_sequence_mcp(
        &loan, &caller("instance-a"), &installed_binding(), &resource_digest(),
    ), Err(LIFECYCLE));
}

#[test]
fn operation_string_alone_preserves_original_renderer_result_path() {
    let host = PrivateToolHost::new();
    let loan = host.borrow(caller("instance-a"), native_declaration(), || Ok(())).expect("borrow");
    host.begin_submission(&loan).expect("submission");
    let root = root("not-native-enabled");
    host.bind_root(&loan, root.clone()).expect("adoption");
    let response = host.invoke_with_native_sequence_mcp(
        &loan,
        &execution(&root, &root.root_execution_id),
        native_request(&root.root_execution_id, PrivateToolOperation::Execute),
        |call| {
            host.submit_result(&authority("instance-a"), result(call, json!({"renderer": true})))
                .expect("unchanged genuine renderer-result fixture");
            Ok(())
        },
        |_| panic!("operation text cannot issue a native proof"),
    ).expect("original renderer route");
    assert_eq!(response["response"], json!({"renderer": true}));
}

#[test]
fn original_execute_dispatches_native_once_and_reuses_shared_bounded_settlement() {
    let host = PrivateToolHost::new();
    let (_session, loan, root) = native_adopted(&host, "native");
    let original = native_request(&root.root_execution_id, PrivateToolOperation::Execute);
    assert_eq!(host.invoke(
        &loan, &execution(&root, &root.root_execution_id), original.clone(),
        |_| panic!("frozen native binding must not fall back to renderer"),
    ), Err("llm.workbench.private_tool.sequence_mcp_adapter_required"));
    for operation in [PrivateToolOperation::Query, PrivateToolOperation::Reconcile] {
        assert_eq!(host.invoke_with_native_sequence_mcp(
            &loan, &execution(&root, &root.root_execution_id),
            native_request(&root.root_execution_id, operation),
            |_| panic!("observation must not emit"),
            |_| panic!("observation must not mint"),
        ).expect("absent"), json!({"state": "absent"}));
    }
    let response = host.invoke_with_native_sequence_mcp(
        &loan, &execution(&root, &root.root_execution_id), original.clone(),
        |_| panic!("native binding must not emit renderer call"),
        |attempt| {
            assert_eq!(attempt.request(), &original);
            assert_eq!(attempt.checkpoint_before_connect(
                &caller("instance-a"), &"f".repeat(64),
            ), Err(SCOPE_MISMATCH));
            let mut wrong_workspace = caller("instance-a");
            wrong_workspace.workspace_id = "other-workspace".to_owned();
            assert_eq!(attempt.checkpoint_before_connect(
                &wrong_workspace, &resource_digest(),
            ), Err(SCOPE_MISMATCH));
            assert_eq!(attempt.checkpoint_before_connect(
                &caller("other-instance"), &resource_digest(),
            ), Err(SCOPE_MISMATCH));
            assert!(matches!(attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()), Err(CONFLICT)));
            attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest())
                .expect("original pending execute before connect");
            assert_eq!(attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest()), Err(CONFLICT));
            let attempt = Arc::new(attempt);
            let mut workers = Vec::new();
            for _ in 0..2 {
                let attempt = Arc::clone(&attempt);
                workers.push(thread::spawn(move || {
                    attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()).map(|_| ())
                }));
            }
            let claims: Vec<_> = workers.into_iter().map(|worker| worker.join().expect("claim thread")).collect();
            assert_eq!(claims.iter().filter(|claim| claim.is_ok()).count(), 1);
            for claim in claims {
                assert!(claim == Ok(()) || claim == Err(CONFLICT));
            }
            assert_eq!(attempt.submit_result(json!({"large": "x".repeat(16_385)})),
                Err("llm.workbench.private_tool.result_too_large"));
            attempt.submit_result(json!({"native": true})).expect("original native settlement");
            assert!(attempt.submit_result(json!({"native": true})).expect("duplicate").duplicate);
            Ok(())
        },
    ).expect("authorized original native execute");
    assert_eq!(response["response"], json!({"native": true}));
    assert!(!host.has_active_resource_operations(&loan).expect("released native operation hold"));
    for operation in [PrivateToolOperation::Execute, PrivateToolOperation::Query, PrivateToolOperation::Reconcile] {
        let request = native_request(&root.root_execution_id, operation);
        assert_eq!(host.invoke_with_native_sequence_mcp(
            &loan, &execution(&root, &root.root_execution_id), request,
            |_| panic!("cached result must not emit"),
            |_| panic!("cached result must not mint again"),
        ).expect("retained result")["response"], json!({"native": true}));
    }
}

#[test]
fn admitted_original_attempt_settles_late_after_cancel_and_retirement_without_erasing_evidence() {
    let host = PrivateToolHost::new();
    let (_session, loan, root) = native_adopted(&host, "late-native");
    let mut retained = None;
    host.invoke_with_native_sequence_mcp(
        &loan, &execution(&root, &root.root_execution_id),
        native_request(&root.root_execution_id, PrivateToolOperation::Execute),
        |_| panic!("native only"),
        |attempt| {
            attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest()).expect("once before connect");
            attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()).expect("first admission");
            attempt.submit_result(common_host_result("unknown")).expect("original unknown evidence");
            retained = Some(attempt);
            Ok(())
        },
    ).expect("unknown business receipt is not replay permission");
    host.mark_root_cancelled(&loan, &root).expect("original native cancellation mirror");
    assert_eq!(host.retire_root(&loan, &root),
        Err("llm.workbench.private_tool.resource_operations_pending"));
    assert_eq!(host.status(&caller("instance-a"), loan.loan_id()).expect("held responsibility").attempts.len(), 1);
    let attempt = retained.as_ref().expect("same typed original attempt");
    assert!(attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest()).is_err());
    assert!(attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()).is_err());
    let terminal = common_host_result("resolved");
    attempt.submit_result(terminal.clone()).expect("late original terminal result without window fabrication");
    assert!(attempt.submit_result(terminal).expect("terminal duplicate").duplicate);
    assert_eq!(attempt.submit_result(common_host_result("unknown")), Err(CONFLICT));
    drop(retained.take());
    host.retire_root(&loan, &root).expect("original coordinated retirement after operation leaves");
}

#[test]
fn original_child_cancel_blocks_every_unadmitted_native_phase() {
    let host = PrivateToolHost::new();
    let (_session, loan, root) = native_adopted(&host, "child-native");
    let child = "child-native-execution";
    assert_eq!(host.invoke_with_native_sequence_mcp(
        &loan, &execution(&root, child), native_request(child, PrivateToolOperation::Execute),
        |_| panic!("native only"),
        |attempt| {
            host.mark_executions_cancelled(&loan, &root, &[child.to_owned()]).expect("original child cancel");
            assert_eq!(attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest()),
                Err("llm.workbench.private_tool.execution_cancelled"));
            assert_eq!(attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()).err(),
                Some("llm.workbench.private_tool.execution_cancelled"));
            assert!(attempt.submit_result(json!({"unadmitted": true})).is_err());
            Err("cancelled before first CallTool".to_owned())
        },
    ), Err(UNKNOWN));
    assert!(!host.has_active_resource_operations(&loan).expect("no leaked lease"));
}

#[test]
fn pending_and_first_deadline_are_required_without_sleep_or_timeout_renewal() {
    for expired in [false, true] {
        let host = PrivateToolHost::new();
        let (_session, loan, root) = native_adopted(&host, "native-phase");
        assert_eq!(host.invoke_with_native_sequence_mcp(
            &loan, &execution(&root, &root.root_execution_id),
            native_request(&root.root_execution_id, PrivateToolOperation::Execute),
            |_| panic!("native only"),
            |attempt| {
                {
                    let mut state = host.lock().expect("fixture state");
                    let pending = state.loans.get_mut(loan.loan_id()).expect("loan")
                        .attempts.get_mut(&(root.root_execution_id.clone(), "attempt-1".to_owned())).expect("attempt");
                    if expired {
                        pending.sequence_mcp.as_mut().expect("original first deadline").expires = Instant::now();
                    } else {
                        pending.phase = PrivateToolAttemptPhase::OutcomeUnknown;
                    }
                }
                assert!(attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest()).is_err());
                assert!(attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()).is_err());
                assert!(attempt.submit_result(json!({"unadmitted": true})).is_err());
                Err("no effect admitted".to_owned())
            },
        ), Err(UNKNOWN));
        assert!(!host.has_active_resource_operations(&loan).expect("no leaked lease"));
    }
}

#[test]
fn proof_rejects_cached_dispatch_input_epoch_hash_root_and_caller_substitution() {
    let changes: [fn(&mut PrivateToolCall); 8] = [
        |call| call.request.arguments = json!({"substituted": true}),
        |call| call.request.current_owner_epoch = Some("other-epoch".to_owned()),
        |call| call.request.request_sha256 = "f".repeat(64),
        |call| call.request.controller_request_sha256 = "f".repeat(64),
        |call| call.request.timeout_ms += 1,
        |call| call.request_id = "other-dispatch".to_owned(),
        |call| call.root.public_execution_ref = "task:other".to_owned(),
        |call| call.caller.workspace_id = "other-workspace".to_owned(),
    ];
    for change in changes {
        let host = PrivateToolHost::new();
        let (_session, loan, root) = native_adopted(&host, "substitution");
        assert_eq!(host.invoke_with_native_sequence_mcp(
            &loan, &execution(&root, &root.root_execution_id),
            native_request(&root.root_execution_id, PrivateToolOperation::Execute),
            |_| panic!("native only"),
            |attempt| {
                {
                    let mut state = host.lock().expect("fixture state");
                    let pending = state.loans.get_mut(loan.loan_id()).expect("loan")
                        .attempts.get_mut(&(root.root_execution_id.clone(), "attempt-1".to_owned())).expect("attempt");
                    change(&mut pending.call);
                }
                assert_eq!(attempt.checkpoint_before_connect(&caller("instance-a"), &resource_digest()), Err(SCOPE_MISMATCH));
                assert_eq!(attempt.claim_first_call_tool(&caller("instance-a"), &resource_digest()).err(), Some(SCOPE_MISMATCH));
                assert_eq!(attempt.submit_result(json!({"substituted": true})), Err(SCOPE_MISMATCH));
                Err("substitution rejected".to_owned())
            },
        ), Err(UNKNOWN));
    }
}
