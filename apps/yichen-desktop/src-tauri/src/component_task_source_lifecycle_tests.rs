use super::*;

fn submitted_task() -> Value {
    json!({"schema_version":"2.0", "operation":"llm.task.submit",
        "caller_idempotency_key":"original-logical-submit", "task_port_ref":COMPONENT_TASK_PORT_REF,
        "external_task_ref":"business:original", "goal":"Original task", "acceptance_contract":{},
        "context":{}, "business_input":{}, "asset_bindings":[]})
}

fn execution_ref() -> String {
    format!("task:{}", "a".repeat(64))
}

fn accepted() -> Value {
    json!({"schema_version":"2.0", "operation":"llm.task.submit.result",
        "caller_idempotency_key":"original-logical-submit", "task_port_ref":COMPONENT_TASK_PORT_REF,
        "admitted":true, "execution_ref":execution_ref()})
}

fn submitted() -> BorrowRecord {
    let mut record = BorrowRecord {
        pin_attempted: true,
        dispatch_started: true,
        ..BorrowRecord::default()
    };
    record
        .observe_submit(&submitted_task(), &accepted())
        .unwrap();
    record
}

fn reports() -> Value {
    json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.pull.result",
        "reports":[{"schema_version":"terminal-report.v1", "execution_ref":execution_ref(),
            "task_port_ref":COMPONENT_TASK_PORT_REF, "external_task_ref":"business:original",
            "report_ref":"terminal-report:original", "report_sha256":"b".repeat(64),
            "final_record_sha256":"c".repeat(64)}]})
}

fn acknowledgement() -> Value {
    json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.ack",
        "caller_idempotency_key":"original-report-ack", "report_ref":"terminal-report:original",
        "disposition":"accepted", "reason":null})
}

fn acknowledged() -> Value {
    json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.ack.result",
        "caller_idempotency_key":"original-report-ack", "report_ref":"terminal-report:original",
        "disposition":"accepted", "acknowledged":true, "acknowledged_at_unix_ms":7, "error":null})
}

fn pull() -> Value {
    json!({"schema_version":"2.0", "operation":"llm.task.terminal-report.pull", "limit":25})
}

#[test]
fn zero_asset_source_responsibility_survives_terminal_observation_until_real_report_ack() {
    let task = submitted_task();
    assert!(task["asset_bindings"].as_array().unwrap().is_empty());
    let mut record = submitted();
    for operation in ["llm.task.get", "llm.task.list", "llm.task.cancel"] {
        record
            .observe_delivery(
                &task,
                &json!({"operation":operation}),
                &json!({"operation":format!("{operation}.result"), "execution_ref":execution_ref(),
                "task":{"lifecycle_state":"terminal"}, "lifecycle_state":"terminal"}),
            )
            .unwrap();
        assert!(
            record.settlement.is_none(),
            "terminal is input cleanup evidence, not source settlement"
        );
    }
    record.observe_delivery(&task, &pull(), &reports()).unwrap();
    assert!(record.report.is_some());
    assert!(record.settlement.is_none());
    assert!(!record.returned);
    record
        .observe_delivery(&task, &acknowledgement(), &acknowledged())
        .unwrap();
    assert_eq!(
        record.settlement.as_ref().unwrap()["kind"],
        "component-original-task-report-acknowledged"
    );
    assert!(
        !record.returned,
        "only the original durable pin finalization can confirm return"
    );
    assert!(!record.may_retry_admission());
}

#[test]
fn original_execution_and_observed_report_cannot_be_exchanged_for_another_task() {
    let mut record = submitted();
    for operation in [
        "llm.task.get",
        "llm.task.cancel",
        "llm.task.terminal-report.pull",
        COMPONENT_DELIVERED_IMAGE_OPERATION,
    ] {
        assert!(record.matches_original_operation(
            &json!({"operation":operation, "execution_ref":execution_ref()})
        ));
        assert!(
            !record.matches_original_operation(&json!({"operation":operation,
            "execution_ref":format!("task:{}", "d".repeat(64))}))
        );
    }
    assert!(
        !record.matches_original_operation(&acknowledgement()),
        "ACK requires the original report first"
    );
    assert!(
        record
            .observe_delivery(&submitted_task(), &acknowledgement(), &acknowledged())
            .is_err()
    );
    record
        .observe_delivery(&submitted_task(), &pull(), &reports())
        .unwrap();
    let mut foreign_ack = acknowledgement();
    foreign_ack["report_ref"] = json!("terminal-report:foreign");
    assert!(!record.matches_original_operation(&foreign_ack));
    assert!(
        record
            .observe_delivery(&submitted_task(), &foreign_ack, &acknowledged())
            .is_err()
    );
    assert!(record.acknowledgement.is_none());
    assert!(record.settlement.is_none());

    for path in [
        "/reports/0/execution_ref",
        "/reports/0/task_port_ref",
        "/reports/0/external_task_ref",
        "/reports/0/report_sha256",
        "/reports/0/final_record_sha256",
    ] {
        let mut foreign = reports();
        *foreign.pointer_mut(path).unwrap() = json!("foreign");
        let mut isolated = submitted();
        let _ = isolated.observe_delivery(&submitted_task(), &pull(), &foreign);
        assert!(
            isolated.report.is_none(),
            "foreign reports cannot mint ACK authority: {path}"
        );
    }
}

#[test]
fn image_read_is_one_fixed_original_operation_not_a_generic_continuation() {
    let record = submitted();
    let request = json!({"operation":COMPONENT_DELIVERED_IMAGE_OPERATION, "execution_ref":execution_ref(),
        "artifact_ref":format!("artifact:{}", "b".repeat(64))});
    assert!(record.matches_original_operation(&request));
    assert!(!BorrowRecord::default().matches_original_operation(&request));
    assert!(!record.matches_original_operation(&json!({"operation":"component.arbitrary.read", "execution_ref":execution_ref()})));
    assert!(!record.owns_continuation(&request), "a matching ref alone does not supply the original pin/holder");
}

#[test]
fn ack_proof_requires_the_complete_real_original_response_and_never_reissues_for_settlement() {
    let mut record = submitted();
    record
        .observe_delivery(&submitted_task(), &pull(), &reports())
        .unwrap();
    for field in [
        "schema_version",
        "operation",
        "caller_idempotency_key",
        "report_ref",
        "disposition",
        "acknowledged",
        "acknowledged_at_unix_ms",
        "error",
    ] {
        let mut wrong = acknowledged();
        wrong.as_object_mut().unwrap().remove(field);
        assert!(
            record
                .observe_delivery(&submitted_task(), &acknowledgement(), &wrong)
                .is_err(),
            "{field}"
        );
        assert!(record.acknowledgement.is_none());
    }
    record
        .observe_delivery(&submitted_task(), &acknowledgement(), &acknowledged())
        .unwrap();
    let retained = record.settlement.clone();
    let mut sends = 0;
    let response = match record.cached_acknowledgement(&acknowledgement()).unwrap() {
        Some(response) => response,
        None => {
            sends += 1;
            Value::Null
        }
    };
    assert_eq!(response, acknowledged());
    assert_eq!(
        sends, 0,
        "failed source settlement retries its receipt, never the Task ACK"
    );
    assert_eq!(record.settlement, retained);
    assert!(!record.returned);
    let mut changed = acknowledgement();
    changed["caller_idempotency_key"] = json!("replacement-ack");
    assert_eq!(record.cached_acknowledgement(&changed), Err(CONFLICT));
}

#[test]
fn known_not_admitted_requires_return_before_a_new_native_attempt_with_the_original_logical_key() {
    let task = submitted_task();
    let rejection = json!({"schema_version":"2.0", "operation":"llm.task.submit.result",
        "caller_idempotency_key":task["caller_idempotency_key"], "task_port_ref":COMPONENT_TASK_PORT_REF,
        "admitted":false, "disposition":"agent_name_pool_exhausted", "retryable":true,
        "retry_after_unix_ms":9, "execution_ref":null, "lifecycle_state":null, "display":null,
        "error":{"code":"agent_name_pool_exhausted"}});
    let mut record = BorrowRecord {
        dispatch_started: true,
        pin_attempted: true,
        ..BorrowRecord::default()
    };
    record.observe_submit(&task, &rejection).unwrap();
    assert_eq!(record.submit_response.as_ref(), Some(&rejection));
    let settlement = record.settlement.as_ref().unwrap();
    assert!(
        settlement.get("request").is_none(),
        "source receipts must not copy business inputs"
    );
    assert_eq!(
        settlement["submission_sha256"],
        submission_digest(&task).unwrap()
    );
    assert!(
        !record.may_retry_admission(),
        "an uncertain finalization cannot replace its pin"
    );
    record.returned = true;
    assert!(record.may_retry_admission());
    let first_attempt = format!("component-task-attempt:{}", ipc::random_hex(24).unwrap());
    let retry_attempt = format!("component-task-attempt:{}", ipc::random_hex(24).unwrap());
    assert_ne!(
        first_attempt, retry_attempt,
        "finalized source pin IDs cannot be re-admitted"
    );
    assert_eq!(
        task["caller_idempotency_key"],
        rejection["caller_idempotency_key"]
    );
    record.interrupted = true;
    assert!(
        !record.may_retry_admission(),
        "a restarted session cannot replay an old logical submit"
    );
}

#[test]
fn unknown_admission_only_binds_exact_current_evidence_and_never_grants_replay_or_no_effect() {
    let mut record = BorrowRecord {
        dispatch_started: true,
        pin_attempted: true,
        ..BorrowRecord::default()
    };
    let current = json!({"schema_version":"2.0", "operation":"llm.task.admission-status.result",
        "caller_idempotency_key":"original-logical-submit", "task_port_ref":COMPONENT_TASK_PORT_REF,
        "execution_ref":execution_ref(), "state":"current", "worker_submitted":true,
        "dispatch_phase":"submitted", "error":null});
    for state in ["not_found", "historical", "unavailable", "unknown"] {
        let mut unknown = current.clone();
        unknown["state"] = json!(state);
        unknown["worker_submitted"] = json!(false);
        unknown["dispatch_phase"] = json!("not_attempted");
        assert_eq!(
            admission_proves_no_worker(&unknown, "original-logical-submit"),
            state == "unavailable",
            "only the existing exact no-worker proof can release inputs; it is still not source settlement"
        );
        assert!(
            record
                .observe_admission(&submitted_task(), &unknown)
                .is_err()
        );
        assert!(record.execution_ref.is_none());
        assert!(record.settlement.is_none());
        assert!(!record.may_retry_admission());
    }
    for field in ["caller_idempotency_key", "task_port_ref", "execution_ref"] {
        let mut foreign = current.clone();
        foreign[field] = json!("foreign");
        assert!(
            record
                .observe_admission(&submitted_task(), &foreign)
                .is_err()
        );
        assert!(record.execution_ref.is_none());
    }
    record
        .observe_admission(&submitted_task(), &current)
        .unwrap();
    assert_eq!(
        record.execution_ref.as_deref(),
        Some(execution_ref().as_str())
    );
    assert!(
        record.submit_response.is_none(),
        "readback cannot fabricate the original submit response"
    );
    assert!(!record.may_retry_admission());
    assert!(record.settlement.is_none());
    let mut uncertain_pin = BorrowRecord {
        pin_attempted: true,
        ..BorrowRecord::default()
    };
    assert!(
        uncertain_pin
            .observe_admission(&submitted_task(), &current)
            .is_err(),
        "a source-pin uncertainty before dispatch cannot query or adopt a Task"
    );
    assert!(!uncertain_pin.owns_continuation(&json!({"operation":"llm.task.list"})));
}

#[test]
fn unfiltered_lists_and_pulls_keep_the_callers_original_filters() {
    let record = submitted();
    let list = json!({"operation":"llm.task.list", "lifecycle_states":["terminal"],
        "terminal_dispositions":["failed"], "limit":7, "cursor":"original-cursor"});
    let original = list.clone();
    assert!(record.matches_original_operation(&list));
    assert_eq!(list, original);
    assert!(record.matches_original_operation(&pull()));
    assert!(!request_names_original_task(&list));
    assert!(!request_names_original_task(&pull()));
    assert!(request_names_original_task(
        &json!({"operation":"llm.task.terminal-report.pull",
        "execution_ref":execution_ref(), "limit":1})
    ));
}

#[test]
fn native_suspend_keeps_only_the_scopes_actually_captured_before_stop_new() {
    use yichen_contracts::ComponentInstanceControlAction;
    let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
    let capture = |feature| {
        fixture.components.capture_standard_tool_scope_for_loan(
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            &fixture.scope.native.owner_person_id,
            &fixture.scope.native.personal_workspace_id,
            COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
            &[feature],
        )
    };
    let mut grants = BTreeMap::from([("llm.task.submit", capture("llm.task.submit").unwrap())]);
    grants.insert(TASK_GET_SLICE, capture(TASK_GET_SLICE).unwrap());
    fixture.control(
        ComponentInstanceControlAction::Suspend,
        fixture.instance.revision,
    );
    assert!(capture("llm.task.submit").is_err());
    assert!(
        capture(TERMINAL_REPORT_ACK_SLICE).is_err(),
        "stop-new cannot mint the missing original ACK grant"
    );
    assert!(continuation_grant(&grants, TERMINAL_REPORT_ACK_SLICE).is_err());
    assert!(continuation_grant(&grants, TERMINAL_REPORT_PULL_SLICE).is_err());
    assert!(continuation_grant(&grants, TASK_CANCEL_SLICE).is_err());
    fixture
        .components
        .with_borrowed_standard_tool_scope(
            continuation_grant(&grants, TASK_GET_SLICE).unwrap(),
            || Ok(()),
        )
        .unwrap();
    let other = crate::component_user_data::loan::tests::NativeFixture::new();
    assert!(
        other
            .components
            .with_borrowed_standard_tool_scope(
                continuation_grant(&grants, TASK_GET_SLICE).unwrap(),
                || Ok(())
            )
            .is_err()
    );
}

#[cfg(windows)]
#[test]
fn real_session_replacement_fences_the_original_task_before_any_get_or_ack() {
    let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let original = process.session();
    assert!(
        original.interruption_proof().is_none(),
        "a hidden/suspended view is not a session exit"
    );
    let mut record = submitted();
    record
        .observe_delivery(&submitted_task(), &pull(), &reports())
        .unwrap();
    let (borrow, workbench) = native_borrow_fixture(&fixture, original.clone(), record);
    let borrow = Arc::new(borrow);
    borrow.subscribe().unwrap();
    let sources = ComponentTaskSources::default();
    let key = (
        fixture.scope.native.owner_person_id.clone(),
        fixture.scope.native.personal_workspace_id.clone(),
        fixture.instance.component_id.clone(),
        fixture.instance.instance_id.clone(),
        "original-logical-submit".into(),
    );
    sources
        .borrows
        .lock()
        .unwrap()
        .insert(key.clone(), Arc::clone(&borrow));
    let private_get = json!({"schema_version":"2.0", "operation":"llm.task.get",
        "execution_ref":format!("task:{}", "d".repeat(64))});
    assert!(
        !borrow
            .record
            .lock()
            .unwrap()
            .matches_original_operation(&private_get)
    );
    let trace = ipc::fresh_trace().unwrap();
    assert_eq!(
        sources.try_call(
            &fixture.identity,
            &fixture.components,
            &workbench,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            TASK_GET_SLICE,
            COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND,
            &trace,
            &private_get
        ),
        Ok(None),
        "an unrelated private execution in the same instance stays on its original Active route"
    );
    let mut private_ack = acknowledgement();
    private_ack["report_ref"] = json!("terminal-report:private-in-the-same-instance");
    assert!(
        !borrow
            .record
            .lock()
            .unwrap()
            .matches_original_operation(&private_ack)
    );
    assert_eq!(
        sources.try_call(
            &fixture.identity,
            &fixture.components,
            &workbench,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            TERMINAL_REPORT_ACK_SLICE,
            TERMINAL_REPORT_ACK_OPERATION,
            &trace,
            &private_ack
        ),
        Ok(None),
        "the ordinary continuation adapter does not redefine public/private Active ACK semantics"
    );
    assert!(borrow.record.lock().unwrap().settlement.is_none());
    assert_eq!(
        sources.try_call(
            &fixture.identity,
            &fixture.components,
            &workbench,
            &fixture.instance.component_id,
            "forged-other-instance",
            TERMINAL_REPORT_ACK_SLICE,
            TERMINAL_REPORT_ACK_OPERATION,
            &trace,
            &acknowledgement()
        ),
        Ok(None)
    );
    assert!(
        fixture
            .components
            .with_authorized_standard_tool_scope(
                &fixture.instance.component_id,
                "forged-other-instance",
                &fixture.scope.native.owner_person_id,
                COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
                &[TERMINAL_REPORT_ACK_SLICE],
                || Ok(())
            )
            .is_err()
    );
    fixture
        .components
        .with_authorized_standard_tool_scope(
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            &fixture.scope.native.owner_person_id,
            COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
            &[TERMINAL_REPORT_ACK_SLICE],
            || Ok(()),
        )
        .unwrap();

    let rejected_key = (
        key.0.clone(),
        key.1.clone(),
        key.2.clone(),
        key.3.clone(),
        "known-rejected-key".into(),
    );
    let (rejected, _) = native_borrow_fixture(
        &fixture,
        original.clone(),
        BorrowRecord {
            settlement: Some(json!({"kind":"component-task-known-not-admitted"})),
            ..BorrowRecord::default()
        },
    );
    let rejected = Arc::new(rejected);
    sources
        .borrows
        .lock()
        .unwrap()
        .insert(rejected_key.clone(), Arc::clone(&rejected));
    sources.remove_if_returned_unadmitted(&rejected_key, &rejected);
    assert!(
        sources.existing(&rejected_key).unwrap().is_some(),
        "uncertain return retains the original evidence"
    );
    rejected.record.lock().unwrap().returned = true;
    sources.remove_if_returned_unadmitted(&rejected_key, &rejected);
    assert!(
        sources.existing(&rejected_key).unwrap().is_none(),
        "confirmed rejection does not build an unbounded history"
    );

    process.restart();
    assert!(borrow.invalidated.load(Ordering::Acquire));
    assert!(original.interruption_proof().is_some());
    assert!(process.session().require_current().is_ok());
    for (task, feature, operation) in [
        (
            json!({"schema_version":"2.0", "operation":"llm.task.get", "execution_ref":execution_ref()}),
            TASK_GET_SLICE,
            COMPONENT_LLM_WORKBENCH_TASK_GET_COMMAND,
        ),
        (
            acknowledgement(),
            TERMINAL_REPORT_ACK_SLICE,
            TERMINAL_REPORT_ACK_OPERATION,
        ),
    ] {
        assert_eq!(
            sources.try_call(
                &fixture.identity,
                &fixture.components,
                &workbench,
                &fixture.instance.component_id,
                &fixture.instance.instance_id,
                feature,
                operation,
                &trace,
                &task
            ),
            Err("llm.workbench.task_interrupted_by_restart"),
            "a known old reference must not return None and fall back to a new manager"
        );
    }
    let record = borrow.record.lock().unwrap();
    assert!(record.acknowledgement.is_none());
    assert!(record.interruption_retired);
    assert!(record.source.is_none());
    assert!(record.scopes.is_empty());
}

#[cfg(windows)]
fn native_borrow_fixture(
    fixture: &crate::component_user_data::loan::tests::NativeFixture,
    session: NativeWorkbenchSession,
    record: BorrowRecord,
) -> (OriginalTaskBorrow, DesktopLlmWorkbenchState) {
    let root = fixture.data_root().join(format!(
        "ordinary-task-source-{}",
        ipc::random_hex(8).unwrap()
    ));
    let layout =
        yichen_runtime::DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&root))
            .unwrap();
    let assets = DesktopWorkbenchAssetState::new(
        layout.clone(),
        Arc::new(yichen_files::ControlledFileRegistry::default()),
    )
    .unwrap();
    let task = submitted_task();
    let native = &fixture.scope.native;
    (
        OriginalTaskBorrow {
            source_owner: None,
            session,
            person_id: native.owner_person_id.clone(),
            workspace_id: native.personal_workspace_id.clone(),
            component_id: fixture.instance.component_id.clone(),
            instance_id: fixture.instance.instance_id.clone(),
            attempt_ref: "component-task-attempt:original-fixture".into(),
            task_type_id: None,
            request: json!({"caller_idempotency_key":task["caller_idempotency_key"],
            "task_port_ref":task["task_port_ref"], "external_task_ref":task["external_task_ref"]}),
            submission_sha256: submission_digest(&task).unwrap(),
            has_assets: false,
            producer_binding: None,
            asset_owner: AuthorizedWorkbenchCallerScope::component(
                &native.owner_person_id,
                &fixture.instance.component_id,
                &fixture.instance.instance_id,
            )
            .unwrap(),
            asset_job: component_asset_job("original-logical-submit"),
            assets,
            record: Mutex::new(record),
            invalidated: AtomicBool::new(false),
            subscription: Mutex::new(None),
        },
        DesktopLlmWorkbenchState::new(layout),
    )
}

#[cfg(windows)]
#[test]
fn a_returned_ack_has_no_cached_authority_bypass_and_closed_memory_follows_the_instance_owner() {
    use yichen_contracts::ComponentInstanceControlAction;
    let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
    let process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let mut record = submitted();
    record
        .observe_delivery(&submitted_task(), &pull(), &reports())
        .unwrap();
    record
        .observe_delivery(&submitted_task(), &acknowledgement(), &acknowledged())
        .unwrap();
    record.returned = true;
    let (borrow, workbench) = native_borrow_fixture(&fixture, process.session(), record);
    let borrow = Arc::new(borrow);
    let sources = ComponentTaskSources::default();
    let key = (
        fixture.scope.native.owner_person_id.clone(),
        fixture.scope.native.personal_workspace_id.clone(),
        fixture.instance.component_id.clone(),
        fixture.instance.instance_id.clone(),
        "closed-original".into(),
    );
    sources
        .borrows
        .lock()
        .unwrap()
        .insert(key.clone(), Arc::clone(&borrow));
    let trace = ipc::fresh_trace().unwrap();
    assert!(
        workbench
            .runtime_bridge()
            .capture_native_session(&fixture.scope, &trace)
            .is_err(),
        "the simulated pipe has no remembered Task/session; a closed submit must never dispatch into it"
    );
    assert_eq!(
        borrow.repeat_submit(
            &fixture.scope,
            &submitted_task(),
            None,
            &fixture.components,
            &workbench,
            &DesktopComponentLlmWorkbenchState::default(),
            &trace
        ),
        Ok(Some(accepted())),
        "only the real cached receipt is returned after the ordinary Active Task gate"
    );
    assert_eq!(
        sources.try_call(
            &fixture.identity,
            &fixture.components,
            &workbench,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            TERMINAL_REPORT_ACK_SLICE,
            TERMINAL_REPORT_ACK_OPERATION,
            &trace,
            &acknowledgement()
        ),
        Ok(None),
        "even an exact cached pair is not a grant once the original borrow has returned"
    );
    let suspended = fixture.control(
        ComponentInstanceControlAction::Suspend,
        fixture.instance.revision,
    );
    assert!(
        borrow
            .repeat_submit(
                &fixture.scope,
                &submitted_task(),
                None,
                &fixture.components,
                &workbench,
                &DesktopComponentLlmWorkbenchState::default(),
                &trace
            )
            .is_err(),
        "a closed receipt is not a retained submit grant after stop-new"
    );
    assert_eq!(
        sources.try_call(
            &fixture.identity,
            &fixture.components,
            &workbench,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            TERMINAL_REPORT_ACK_SLICE,
            TERMINAL_REPORT_ACK_OPERATION,
            &trace,
            &acknowledgement()
        ),
        Ok(None)
    );
    assert!(
        fixture
            .components
            .with_authorized_standard_tool_scope(
                &fixture.instance.component_id,
                &fixture.instance.instance_id,
                &fixture.scope.native.owner_person_id,
                COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
                &[TERMINAL_REPORT_ACK_SLICE],
                || Ok(())
            )
            .is_err()
    );
    assert!(
        sources.existing(&key).unwrap().is_some(),
        "suspension is not actual owner retirement"
    );

    let (mut uncertain, _) = native_borrow_fixture(
        &fixture,
        process.session(),
        BorrowRecord {
            pin_attempted: true,
            ..BorrowRecord::default()
        },
    );
    uncertain.source_owner = Some(std::sync::Weak::new());
    let uncertain = Arc::new(uncertain);
    let uncertain_key = (
        key.0.clone(),
        key.1.clone(),
        key.2.clone(),
        key.3.clone(),
        "unknown-original".into(),
    );
    sources
        .borrows
        .lock()
        .unwrap()
        .insert(uncertain_key.clone(), Arc::clone(&uncertain));
    fixture.control(ComponentInstanceControlAction::Destroy, suspended.revision);
    sources.prune_closed_instances(&fixture.components);
    assert!(sources.existing(&key).unwrap().is_none());
    assert!(
        sources.existing(&uncertain_key).unwrap().is_some(),
        "neither a dead weak owner nor unavailable instance can erase uncertain durable responsibility"
    );
}
