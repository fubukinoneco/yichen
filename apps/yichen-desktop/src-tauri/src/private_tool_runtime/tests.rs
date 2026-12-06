use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

use crate::private_tool_host::{PrivateToolLoanPhase, PrivateToolOperation};

#[test]
fn worker_profile_origin_rejects_dev_external_userinfo_and_wrong_transport_origins() {
    #[cfg(windows)]
    let legitimate = "http://tauri.localhost/index.html";
    #[cfg(not(windows))]
    let legitimate = "tauri://localhost/index.html";
    assert!(worker_app_origin(&tauri::Url::parse(legitimate).unwrap()));
    for rejected in [
        "http://127.0.0.1:1420",
        "http://localhost:1420",
        "https://example.com/",
        "http://tauri.localhost.attacker.invalid/",
        "http://user@tauri.localhost/",
        "http://tauri.localhost:1420/",
        "file:///C:/application/index.html",
        "data:text/html,untrusted",
    ] {
        assert!(
            !worker_app_origin(&tauri::Url::parse(rejected).unwrap()),
            "{rejected}"
        );
    }
}

#[test]
fn worker_ipc_requires_the_packaged_main_renderer_even_with_a_browser_child() {
    use crate::ipc_caller::mock_main_with_child;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{
        INVOKE_KEY, MockRuntime, assert_ipc_response, mock_builder, mock_context, noop_assets,
    };
    use tauri::webview::InvokeRequest;

    #[tauri::command]
    fn worker_surface_probe(caller: Webview<MockRuntime>) -> Result<&'static str, &'static str> {
        require_worker_window(&caller)?;
        Ok("admitted")
    }

    struct Caller<'a>(&'a Webview<MockRuntime>);

    impl AsRef<Webview<MockRuntime>> for Caller<'_> {
        fn as_ref(&self) -> &Webview<MockRuntime> {
            self.0
        }
    }

    let app = mock_builder()
        .invoke_handler(tauri::generate_handler![worker_surface_probe])
        .build(mock_context(noop_assets()))
        .expect("mock app");
    let (main, child) = mock_main_with_child(&app);
    let packaged = main.url().expect("packaged renderer URL");
    assert!(worker_app_origin(&packaged));
    assert_eq!(child.url().expect("child URL"), packaged);
    let request = || InvokeRequest {
        cmd: "worker_surface_probe".into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: packaged.clone(),
        body: InvokeBody::default(),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_owned(),
    };
    assert_ipc_response(&main, request(), Ok("admitted"));
    assert_ipc_response(
        &Caller(&child),
        request(),
        Err("llm.workbench.private_tool.owner_window_required"),
    );

    // Leave the IPC origin local so the worker's own live URL check is under test.
    main.navigate("http://127.0.0.1:1420/".parse().expect("development URL"))
        .expect("navigate mock renderer");
    assert_ipc_response(
        &main,
        request(),
        Err("llm.workbench.private_tool.worker_app_origin_required"),
    );
}

#[test]
fn new_private_component_wrappers_always_use_the_formal_window_guard_before_native_work() {
    let source = include_str!("../component_llm_workbench.rs");
    for command in [
        "component_llm_workbench_private_tools_prepare",
        "component_llm_workbench_private_task_submit",
    ] {
        let function = source
            .split_once(&format!("async fn {command}("))
            .unwrap()
            .1;
        let prefix = function
            .split_once("tauri::async_runtime::spawn_blocking")
            .unwrap()
            .0;
        assert!(prefix.contains("caller: Webview,"), "{command}");
        assert!(
            prefix
                .trim_end()
                .ends_with("crate::private_tool_runtime::require_worker_window(&caller)?;"),
            "{command}"
        );
        assert!(
            !prefix.contains("module_ref.is_some()"),
            "{command} must cover tool-less requests too"
        );
    }
}

#[test]
fn production_prepare_pending_recovery_holds_no_receipt_lock_across_auth_or_capture() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let auth = Arc::new(Mutex::new(()));
    let guard = auth.lock().unwrap();
    let (entered, arrived) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let worker = {
        let state = state.clone();
        let caller = caller.clone();
        let auth = Arc::clone(&auth);
        let calls = Arc::clone(&calls);
        thread::spawn(move || {
            state.register_prepared_for_request_with_resources(
                caller,
                "pending-command",
                "port:test/component",
                "submit-1",
                json!({"resources":["original"]}),
                prepared(),
                move |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    entered.send(()).unwrap();
                    let _auth = auth.lock().unwrap();
                    Ok(RuntimeResourceHoldings::default())
                },
            )
        })
    };
    arrived
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    // This models recover's existing identity -> receipt order while the
    // producer is waiting to recheck that exact identity after capture.
    let (recovered, recovery) = mpsc::channel();
    let recover_thread = {
        let state = state.clone();
        thread::spawn(move || {
            let result = state.recover_preparation(
                &owner(),
                "main",
                "component.test",
                "instance-a",
                "pending-command",
            );
            let _ = recovered.send(result);
        })
    };
    assert_eq!(
        recovery
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("recover must not wait for capture/auth")
            .unwrap(),
        json!({"state":"absent"})
    );
    assert!(
        state
            .register_prepared_for_request_with_resources(
                caller.clone(),
                "pending-command",
                "port:test/component",
                "submit-1",
                json!({"resources":["original"]}),
                prepared(),
                |_| panic!("the same pending command cannot capture a second grant")
            )
            .is_err()
    );
    assert!(
        state
            .register_prepared_for_request_with_resources(
                caller,
                "pending-command",
                "port:test/component",
                "submit-1",
                json!({"resources":["replacement"]}),
                prepared(),
                |_| panic!("resource substitution cannot pass the dedup fence")
            )
            .is_err()
    );
    drop(guard);
    let registered = worker.join().unwrap().unwrap();
    recover_thread.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        state
            .recover_preparation(
                &owner(),
                "main",
                "component.test",
                "instance-a",
                "pending-command"
            )
            .unwrap()["registration"]["loan_id"],
        registered.loan_id
    );
    assert_eq!(state.loans.lock().unwrap().len(), 1);
}

#[test]
fn production_failed_capture_records_its_original_failure_without_reborrowing_on_retry() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    assert!(matches!(
        state.register_prepared_for_request_with_resources(
            caller.clone(),
            "failed-capture",
            "port:test/component",
            "submit-1",
            json!({"resources":["original"]}),
            prepared(),
            |_| Err("component.private_tool_scope_denied")
        ),
        Err("component.private_tool_scope_denied")
    ));
    assert!(matches!(
        state.register_prepared_for_request_with_resources(
            caller,
            "failed-capture",
            "port:test/component",
            "submit-1",
            json!({"resources":["original"]}),
            prepared(),
            |_| panic!("a known original failure does not authorize another borrow")
        ),
        Err("component.private_tool_scope_denied")
    ));
    assert!(state.loans.lock().unwrap().is_empty());
}

#[test]
fn real_handler_lease_keeps_an_unknown_snapshot_until_late_io_and_the_same_result_settle() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, _) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    let mut full_call = None;
    submission
        .host_call(
            &submission.parent_request_id(),
            HOST_OPERATION,
            attempt(&submission, PrivateToolOperation::Execute),
            |call| {
                let value = serde_json::to_value(call).unwrap();
                full_call = Some(value.clone());
                state
                    .measurement(
                        &owner(),
                        "main",
                        PrivateToolMeasurementOperation::Begin {
                            call: value.clone(),
                        },
                    )
                    .unwrap();
                let pending = state
                    .measurements
                    .begin_io(
                        &value,
                        PrivateToolIoKind::Read,
                        "resource:original",
                        "documents/original.json",
                        0,
                    )
                    .unwrap();
                let domain = || PrivateToolDomainOutcome {
                    status: "outcome_unknown".to_owned(),
                    disposition: "outcome_unknown".to_owned(),
                    retryable: false,
                    retry_after_unix_ms: None,
                    result: Value::Null,
                    error: None,
                };
                let snapshot = state
                    .measurement(
                        &owner(),
                        "main",
                        PrivateToolMeasurementOperation::Complete {
                            call: value.clone(),
                            outcome: domain(),
                        },
                    )
                    .unwrap();
                let mut first = resolved(call);
                first.result = receipt_host_result(&snapshot);
                state.result(&owner(), "main", first).unwrap();
                assert!(
                    !submission.loan.execution_leases.lock().unwrap().is_empty(),
                    "pending native IO still owns a real lease"
                );
                assert!(
                    submission
                        .host_call(
                            &submission.parent_request_id(),
                            HOST_OPERATION,
                            released(&submission, "retired", root()),
                            |_| panic!("retirement cannot Execute")
                        )
                        .is_err()
                );
                state
                    .measurements
                    .finish_io(pending, PrivateToolIoOutcome::Read { bytes: 4 })
                    .unwrap();
                let late = state
                    .measurement(
                        &owner(),
                        "main",
                        PrivateToolMeasurementOperation::Complete {
                            call: value,
                            outcome: domain(),
                        },
                    )
                    .unwrap();
                let mut settled = resolved(call);
                settled.result = receipt_host_result(&late);
                state.result(&owner(), "main", settled).unwrap();
                assert!(submission.loan.execution_leases.lock().unwrap().is_empty());
                Ok(())
            },
        )
        .expect("original Unknown response remains available");
    submission
        .host_call(
            &submission.parent_request_id(),
            HOST_OPERATION,
            released(&submission, "retired", root()),
            |_| panic!("retirement cannot Execute"),
        )
        .unwrap();
    assert!(submission.is_released());
    assert!(
        state
            .measurement(
                &owner(),
                "main",
                PrivateToolMeasurementOperation::Reconcile {
                    call: full_call.unwrap()
                }
            )
            .is_err(),
        "retired execution authority cannot be reconstructed from the old call"
    );
}

fn receipt_host_result(receipt: &Value) -> Value {
    let mut result = receipt["domain"].as_object().unwrap().clone();
    result.extend(receipt["host"].as_object().unwrap().clone());
    Value::Object(result)
}

fn owner() -> CapturedOwner {
    CapturedOwner {
        epoch: "auth-epoch-1".to_owned(),
        person_id: "owner-1".to_owned(),
        workspace_id: "workspace-1".to_owned(),
        principal_id: "principal-1".to_owned(),
        device_id: "device-1".to_owned(),
    }
}

fn caller(instance: &str) -> AuthorizedPrivateToolCaller {
    AuthorizedPrivateToolCaller {
        owner: owner(),
        caller: NativeCallerScope::new(
            "owner-1",
            "workspace-1",
            PrivateToolCallerKind::Component,
            "component.test",
            instance,
        )
        .expect("native caller"),
        producer_binding: None,
        session: None,
    }
}

#[test]
fn prepare_receipt_is_only_never_submitted_and_unused_history_cannot_regrant() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let registration = state
        .register_prepared_for_request(
            caller.clone(),
            "u51-original",
            "port:test/component",
            "submit-1",
            json!({"tools":"original"}),
            prepared(),
        )
        .unwrap();
    let recover = || {
        state.recover_preparation(
            &owner(),
            "main",
            "component.test",
            "instance-a",
            "u51-original",
        )
    };
    assert_eq!(
        recover().unwrap()["registration"]["loan_id"],
        registration.loan_id
    );
    state
        .release_unsubmitted(&caller, &registration.loan_id)
        .unwrap();
    let history = recover().unwrap();
    assert_eq!(history["registration"]["loan_id"], registration.loan_id);
    assert_eq!(
        state
            .status(&owner(), "main", &registration.loan_id)
            .unwrap()
            .phase,
        PrivateToolLoanPhase::Released
    );
    assert!(
        state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "cannot-resurrect",
                "port:test/component",
                "submit-1"
            )
            .is_err()
    );
    assert!(
        state
            .loan(&registration.loan_id)
            .unwrap()
            .original_request_id
            .lock()
            .unwrap()
            .is_none()
    );

    let submitted = state
        .register_prepared_for_request(
            caller.clone(),
            "u51-submitting",
            "port:test/component",
            "submit-2",
            json!({"tools":"original"}),
            prepared(),
        )
        .unwrap();
    state
        .begin_submission(
            &caller,
            &submitted.loan_id,
            "real-native-submission",
            "port:test/component",
            "submit-2",
        )
        .unwrap();
    assert!(matches!(
        state.recover_preparation(
            &owner(),
            "main",
            "component.test",
            "instance-a",
            "u51-submitting"
        ),
        Err("llm.workbench.private_tool.prepare_already_submitted")
    ));
    assert!(matches!(
        state.register_prepared_for_request(
            caller,
            "u51-submitting",
            "port:test/component",
            "submit-2",
            json!({"tools":"original"}),
            prepared()
        ),
        Err("llm.workbench.private_tool.prepare_already_submitted")
    ));
}

#[cfg(windows)]
#[test]
fn actual_native_session_change_interrupts_old_loans_and_never_submitted_recovery_only() {
    use crate::component_user_data::loan::tests::NativeFixture;
    let fixture = NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let session = process.session();
    let state = DesktopPrivateToolState::new();
    let caller = AuthorizedPrivateToolCaller::component(
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
    )
    .unwrap()
    .with_workbench_session(&fixture.scope, session.clone())
    .unwrap();
    let registration = state
        .register_prepared_for_request(
            caller.clone(),
            "actual-session-prepare",
            "port:test/component",
            "submit-1",
            json!({"tools":"original"}),
            prepared(),
        )
        .unwrap();
    let owner = CapturedOwner::from(&fixture.scope);
    let recover = || {
        state.recover_preparation(
            &owner,
            "main",
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            "actual-session-prepare",
        )
    };
    assert_eq!(
        recover().unwrap()["registration"]["loan_id"],
        registration.loan_id
    );
    state
        .release_unsubmitted(&caller, &registration.loan_id)
        .unwrap();
    assert_eq!(
        recover().unwrap()["registration"]["loan_id"],
        registration.loan_id
    );
    process.restart();
    assert!(session.interruption_proof().unwrap().matches(
        &fixture.scope.native.owner_person_id,
        &fixture.scope.native.personal_workspace_id,
        session.runtime_instance_ref()
    ));
    assert!(
        session.ended_proof().is_some(),
        "actual old child was stopped/reaped"
    );
    assert!(matches!(
        recover(),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    assert!(matches!(
        state.status(&owner, "main", &registration.loan_id),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    assert!(
        state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "old-prepare-cannot-submit",
                "port:test/component",
                "submit-1"
            )
            .is_err()
    );
    let fresh_caller = AuthorizedPrivateToolCaller::component(
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
    )
    .unwrap()
    .with_workbench_session(&fixture.scope, process.session())
    .unwrap();
    let fresh = state
        .register_prepared_for_request(
            fresh_caller,
            "fresh-session-prepare",
            "port:test/component",
            "submit-2",
            json!({"tools":"fresh"}),
            prepared(),
        )
        .unwrap();
    assert_ne!(registration.loan_id, fresh.loan_id);
    assert_eq!(
        state.status(&owner, "main", &fresh.loan_id).unwrap().phase,
        PrivateToolLoanPhase::Borrowed
    );
}

#[cfg(windows)]
#[test]
fn actual_manager_invalidation_wakes_the_original_pending_tool_without_reexecution() {
    use crate::component_user_data::loan::tests::NativeFixture;
    let fixture = NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let state = DesktopPrivateToolState::new();
    let caller = AuthorizedPrivateToolCaller::component(
        &fixture.scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
    )
    .unwrap()
    .with_workbench_session(&fixture.scope, process.session())
    .unwrap();
    let (registration, releases) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    let (emitted, received) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    let join = thread::spawn(move || {
        let outcome = submission.host_call(
            &submission.parent_request_id(),
            HOST_OPERATION,
            attempt(&submission, PrivateToolOperation::Execute),
            |call| {
                emitted.send(serde_json::to_value(call).unwrap()).unwrap();
                Ok(())
            },
        );
        finished.send(outcome).unwrap();
    });
    let original = received
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    process.restart();
    assert!(matches!(
        result
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap(),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    join.join().unwrap();
    assert_eq!(
        releases.load(Ordering::SeqCst),
        0,
        "wakeup alone is not a release receipt"
    );
    assert!(matches!(
        state.claim(&CapturedOwner::from(&fixture.scope), "main", &original),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    state.retire_observed_sessions();
    assert_eq!(
        releases.load(Ordering::SeqCst),
        1,
        "actual ended process permits original local cleanup"
    );
}

#[test]
fn production_submission_can_abort_only_before_the_original_dispatch_boundary() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    let unstarted = submit(&state, &caller, &registration);
    unstarted
        .abort_before_dispatch()
        .expect("native route failed before send");
    assert!(unstarted.mark_dispatch_started().is_err());
    assert!(unstarted.is_released());
    assert_eq!(releases.load(Ordering::SeqCst), 1);

    let (registration, releases) = register(&state, &caller);
    let sent = submit(&state, &caller, &registration);
    sent.mark_dispatch_started()
        .expect("original send boundary");
    assert!(sent.abort_before_dispatch().is_err());
    assert!(!sent.is_released());
    assert_eq!(releases.load(Ordering::SeqCst), 0);
}

#[test]
fn production_unused_withdrawal_is_owner_window_bound_and_never_cancels_a_submitted_loan() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    assert!(
        state
            .release_unused_from_window(&owner(), "component", &registration.loan_id)
            .is_err()
    );
    assert!(
        state
            .release_unused_from_window(
                &CapturedOwner {
                    epoch: "different".to_owned(),
                    ..owner()
                },
                "main",
                &registration.loan_id
            )
            .is_err()
    );
    state
        .release_unused_from_window(&owner(), "main", &registration.loan_id)
        .expect("unused positive ACK");
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    let (registration, releases) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    assert!(
        state
            .release_unused_from_window(&owner(), "main", &registration.loan_id)
            .is_err()
    );
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    assert!(!submission.is_released());
}

#[test]
fn production_prepare_receipt_recovers_only_the_exact_original_command_without_a_second_borrow() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let draft = json!({"private": "tool metadata, not authority"});
    let first = state
        .register_prepared_for_request(
            caller.clone(),
            "prepare-command-1",
            "port:test/component",
            "submit-1",
            draft.clone(),
            prepared(),
        )
        .expect("first prepare");
    let repeated = state
        .register_prepared_for_request(
            caller.clone(),
            "prepare-command-1",
            "port:test/component",
            "submit-1",
            draft.clone(),
            prepared(),
        )
        .expect("lost ACK recovery");
    assert_eq!(first.loan_id, repeated.loan_id);
    assert_eq!(state.loans.lock().expect("loans").len(), 1);
    assert!(
        state
            .register_prepared_for_request(
                caller.clone(),
                "prepare-command-1",
                "port:test/component",
                "submit-1",
                json!({"private": "changed"}),
                prepared()
            )
            .is_err()
    );
    assert!(
        state
            .register_prepared_for_request(
                caller.clone(),
                "prepare-command-1",
                "port:test/component",
                "different-submit",
                draft.clone(),
                prepared()
            )
            .is_err()
    );
    let recovered = state
        .recover_preparation(
            &owner(),
            "main",
            "component.test",
            "instance-a",
            "prepare-command-1",
        )
        .expect("read original receipt only");
    assert_eq!(recovered["state"], "prepared");
    assert_eq!(recovered["registration"]["loan_id"], first.loan_id);
    assert_eq!(
        state
            .recover_preparation(
                &owner(),
                "main",
                "component.test",
                "instance-b",
                "prepare-command-1"
            )
            .expect("not another caller"),
        json!({"state": "absent"})
    );
    assert_eq!(
        state
            .recover_preparation(
                &CapturedOwner {
                    epoch: "new-epoch".to_owned(),
                    ..owner()
                },
                "main",
                "component.test",
                "instance-a",
                "prepare-command-1"
            )
            .expect("not another epoch"),
        json!({"state": "absent"})
    );
    assert!(
        state
            .recover_preparation(
                &owner(),
                "component",
                "component.test",
                "instance-a",
                "prepare-command-1"
            )
            .is_err()
    );
    let sibling = state
        .register_prepared_for_request(
            caller.clone(),
            "prepare-command-2",
            "port:test/component",
            "submit-1",
            draft,
            prepared(),
        )
        .expect("new command, separate loan");
    assert_ne!(first.loan_id, sibling.loan_id);
    state
        .release_unused_from_window(&owner(), "main", &first.loan_id)
        .expect("returned first loan");
    assert_eq!(
        state
            .recover_preparation(
                &owner(),
                "main",
                "component.test",
                "instance-a",
                "prepare-command-1"
            )
            .expect("same original receipt remains")["registration"]["loan_id"],
        first.loan_id
    );
    assert_eq!(
        state
            .status(&owner(), "main", &first.loan_id)
            .expect("receipt is not live grant")
            .phase,
        PrivateToolLoanPhase::Released
    );
    assert_eq!(
        state
            .status(&owner(), "main", &sibling.loan_id)
            .expect("sibling unchanged")
            .phase,
        PrivateToolLoanPhase::Borrowed
    );
}

#[test]
fn production_preparation_and_submission_keep_the_exact_original_producer_binding() {
    let state = DesktopPrivateToolState::new();
    let mut caller = caller("instance-a");
    caller.producer_binding = Some(serde_json::from_value(json!({
        "schema_version": 1, "provider_id": "component.test", "type_id": "component.test.read",
        "type_version": 1, "owner_adapter": "workbench.component.v2", "principal_id": "principal-1",
        "workspace_id": "workspace-1", "source_id": "workspace-1", "component_id": "component.test",
        "component_version": "1.0.0", "instance_id": "instance-a",
        "catalog": {"generation": 1, "catalog_hash": "a".repeat(64)}
    })).expect("original native producer binding"));
    caller
        .producer_binding
        .as_ref()
        .expect("binding")
        .validate()
        .expect("original schema");
    let (registration, _) = register(&state, &caller);
    let mut changed = caller.clone();
    changed.producer_binding.as_mut().expect("binding").type_id = "component.test.other".to_owned();
    assert!(
        state
            .begin_submission(
                &changed,
                &registration.loan_id,
                "native-original-1",
                "port:test/component",
                "submit-1"
            )
            .is_err()
    );
    let _original = submit(&state, &caller, &registration);
}

pub(super) fn prepared() -> PreparedPrivateToolPackages {
    // The runtime transports this opaque, already prepared metadata. The real
    // package schema and digests are tested in the original Python owner.
    PreparedPrivateToolPackages::from_sidecar_response(json!({
        "schema_version": "1.0", "declaration_sha256": "a".repeat(64),
        "packages": [{"prepared_package": "caller-metadata"}],
        "bindings": [{"package_id": "caller.tools", "package_version": 1,
            "package_digest": "b".repeat(64), "handler_ref": "caller.write",
            "host_operation": "llm.workbench.tool_packages.call", "max_result_bytes": 16384}],
    }))
    .expect("trusted prepared response")
}

fn register(
    state: &DesktopPrivateToolState,
    caller: &AuthorizedPrivateToolCaller,
) -> (PrivateToolLoanRegistration, Arc<AtomicUsize>) {
    let releases = Arc::new(AtomicUsize::new(0));
    let release_count = Arc::clone(&releases);
    let registration = state
        .register_prepared(
            caller.clone(),
            "port:test/component",
            "submit-1",
            prepared(),
            move || {
                release_count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .expect("registered after original host grant");
    (registration, releases)
}

fn submit(
    state: &DesktopPrivateToolState,
    caller: &AuthorizedPrivateToolCaller,
    registration: &PrivateToolLoanRegistration,
) -> PrivateToolSubmission {
    state
        .begin_submission(
            caller,
            &registration.loan_id,
            "native-original-1",
            "port:test/component",
            "submit-1",
        )
        .expect("one original native submission")
}

fn root() -> Value {
    json!({"root_execution_id": "root-a", "public_execution_ref": "task:root-a",
        "external_task_ref": null})
}

fn request(operation: PrivateToolOperation) -> GenericTransportRequest {
    GenericTransportRequest {
        schema_version: "1.0".to_owned(),
        operation,
        package_id: "caller.tools".to_owned(),
        package_version: 1,
        package_digest: "b".repeat(64),
        handler_ref: "caller.write".to_owned(),
        host_operation: "llm.workbench.tool_packages.call".to_owned(),
        attempt_ref: "attempt-1".to_owned(),
        idempotency_key: "attempt-key-1".to_owned(),
        effect_receipt_ref: None,
        current_owner_epoch: Some("owner-epoch-1".to_owned()),
        arguments: json!({}),
        execution_id: "root-a".to_owned(),
        generation: 7,
        step_id: "step-1".to_owned(),
        controller_request_sha256: "c".repeat(64),
        timeout_ms: 1000,
        request_sha256: "d".repeat(64),
    }
}

pub(super) fn attempt(
    submission: &PrivateToolSubmission,
    operation: PrivateToolOperation,
) -> Value {
    json!({"kind": "attempt", "loan_id": submission.loan.handle.loan_id(),
        "root": root(), "request": request(operation)})
}

fn released(submission: &PrivateToolSubmission, reason: &str, root: Value) -> Value {
    json!({"kind": "release", "loan_id": submission.loan.handle.loan_id(),
        "reason": reason, "root": root})
}

fn resolved(call: &PrivateToolCall) -> PrivateToolResultSubmission {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../private_tool_host/host_result_fixtures.json"
    ))
    .expect("real common HostResult fixture");
    PrivateToolResultSubmission {
        loan_id: call.loan_id.clone(),
        request_id: call.request_id.clone(),
        authority_token: call.authority_token.clone(),
        execution_id: call.request.execution_id.clone(),
        generation: call.request.generation,
        attempt_ref: call.request.attempt_ref.clone(),
        controller_request_sha256: call.request.controller_request_sha256.clone(),
        request_sha256: call.request.request_sha256.clone(),
        result: fixtures["resolved"].clone(),
    }
}

#[test]
fn prepared_metadata_is_only_the_private_outer_loan_and_cannot_change_original_task_binding() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, _) = register(&state, &caller);
    assert!(
        state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "native-original-1",
                "port:wrong",
                "submit-1"
            )
            .is_err()
    );
    assert!(
        state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "native-original-1",
                "port:test/component",
                "wrong-key"
            )
            .is_err()
    );
    assert!(
        state
            .begin_submission(
                &super::tests::caller("instance-b"),
                &registration.loan_id,
                "native-original-1",
                "port:test/component",
                "submit-1"
            )
            .is_err()
    );
    let submission = submit(&state, &caller, &registration);
    assert_eq!(
        submission.tool_loan().expect("private envelope"),
        json!({
            "schema_version": "1.0", "loan_id": registration.loan_id,
            "declaration_sha256": "a".repeat(64), "packages": [{"prepared_package": "caller-metadata"}],
        })
    );
    assert!(
        state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "native-original-1",
                "port:test/component",
                "submit-1"
            )
            .is_err()
    );
    assert!(
        state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "native-original-2",
                "port:test/component",
                "submit-1"
            )
            .is_err()
    );
}

#[test]
fn native_owner_epoch_device_workspace_principal_and_actual_main_window_are_required() {
    let state = DesktopPrivateToolState::new();
    let (registration, _) = register(&state, &caller("instance-a"));
    assert_eq!(
        state
            .status(&owner(), "main", &registration.loan_id)
            .expect("owner status")
            .phase,
        PrivateToolLoanPhase::Borrowed
    );
    assert!(
        state
            .status(&owner(), "component-view", &registration.loan_id)
            .is_err()
    );
    for changed in [
        CapturedOwner {
            epoch: "new-epoch".to_owned(),
            ..owner()
        },
        CapturedOwner {
            person_id: "other-owner".to_owned(),
            ..owner()
        },
        CapturedOwner {
            workspace_id: "other-workspace".to_owned(),
            ..owner()
        },
        CapturedOwner {
            principal_id: "other-principal".to_owned(),
            ..owner()
        },
        CapturedOwner {
            device_id: "other-device".to_owned(),
            ..owner()
        },
    ] {
        assert!(
            state
                .status(&changed, "main", &registration.loan_id)
                .is_err()
        );
    }
}

#[test]
fn only_exact_original_request_positive_pre_adoption_failure_releases_once() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    for code in [
        "llm.workbench.request_invalid",
        "llm.workbench.runtime_unavailable",
        "sidecar.request_cancelled",
        "sidecar.protocol_timed_out",
    ] {
        assert!(
            submission
                .rejected_before_adoption("native-original-1", code)
                .is_err()
        );
    }
    assert!(
        submission
            .rejected_before_adoption("native-original-other", REJECTED_BEFORE_ADOPTION)
            .is_err()
    );
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    submission
        .rejected_before_adoption("native-original-1", REJECTED_BEFORE_ADOPTION)
        .expect("positive original manager failure");
    submission
        .rejected_before_adoption("native-original-1", REJECTED_BEFORE_ADOPTION)
        .expect("same original failure may be observed twice");
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    assert_eq!(
        state
            .status(&owner(), "main", &registration.loan_id)
            .expect("released status")
            .phase,
        PrivateToolLoanPhase::Released
    );
    assert!(submission.tool_loan().is_err());
}

#[test]
fn trusted_callback_parent_operation_loan_and_shape_cannot_select_a_different_borrower() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, _) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    let payload = attempt(&submission, PrivateToolOperation::Query);
    assert!(
        submission
            .host_call(
                "foreign-parent",
                HOST_OPERATION,
                payload.clone(),
                |_| panic!("no execute")
            )
            .is_err()
    );
    assert!(
        submission
            .host_call(
                &submission.parent_request_id(),
                "foreign-operation",
                payload.clone(),
                |_| panic!("no execute")
            )
            .is_err()
    );
    let mut forged = payload.clone();
    forged["loan_id"] = json!("other-loan");
    assert!(
        submission
            .host_call(
                &submission.parent_request_id(),
                HOST_OPERATION,
                forged,
                |_| panic!("no execute")
            )
            .is_err()
    );
    let mut extra = payload.clone();
    extra["owner_person_id"] = json!("owner-1");
    assert!(
        submission
            .host_call(
                &submission.parent_request_id(),
                HOST_OPERATION,
                extra,
                |_| panic!("no execute")
            )
            .is_err()
    );
    assert_eq!(
        submission
            .host_call(
                &submission.parent_request_id(),
                HOST_OPERATION,
                payload,
                |_| panic!("query never dispatches")
            )
            .expect("trusted query absent"),
        json!({"state": "absent"})
    );
    assert!(
        submission
            .rejected_before_adoption("native-original-1", REJECTED_BEFORE_ADOPTION)
            .is_err()
    );
}

#[test]
fn authentic_native_claim_and_full_common_result_settle_without_an_active_view() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    let response = submission
        .host_call(
            &submission.parent_request_id(),
            HOST_OPERATION,
            attempt(&submission, PrivateToolOperation::Execute),
            |call| {
                let original = serde_json::to_value(call).expect("native event");
                assert_eq!(
                    state
                        .claim(&owner(), "main", &original)
                        .expect("authentic call"),
                    json!({"authorized": true})
                );
                let mut forged = original;
                forged["authority_token"] = json!("guessed-token");
                assert!(state.claim(&owner(), "main", &forged).is_err());
                assert!(
                    state
                        .result(
                            &CapturedOwner {
                                epoch: "new-epoch".to_owned(),
                                ..owner()
                            },
                            "main",
                            resolved(call)
                        )
                        .is_err()
                );
                state
                    .result(&owner(), "main", resolved(call))
                    .map_err(str::to_owned)?;
                Ok(())
            },
        )
        .expect("real HostResult, not event ACK");
    assert_eq!(response["state"], "completed");
    assert_eq!(response["response"]["disposition"], "applied");
    assert!(response["response"]["measurement_provenance"].is_array());
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    assert_eq!(
        state
            .status(&owner(), "main", &registration.loan_id)
            .expect("no view check")
            .phase,
        PrivateToolLoanPhase::Active
    );
}

#[test]
fn unknown_emit_failure_is_retained_and_query_never_dispatches_execute_again() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    assert_eq!(
        submission.host_call(
            &submission.parent_request_id(),
            HOST_OPERATION,
            attempt(&submission, PrivateToolOperation::Execute),
            |_| Err("delivery uncertain".to_owned())
        ),
        Err("llm.workbench.private_tool.outcome_unknown")
    );
    assert_eq!(
        submission.host_call(
            &submission.parent_request_id(),
            HOST_OPERATION,
            attempt(&submission, PrivateToolOperation::Query),
            |_| panic!("must not execute")
        ),
        Err("llm.workbench.private_tool.outcome_unknown")
    );
    assert_eq!(releases.load(Ordering::SeqCst), 0);
    assert_eq!(
        state
            .status(&owner(), "main", &registration.loan_id)
            .expect("unknown retained")
            .phase,
        PrivateToolLoanPhase::Active
    );
    assert!(
        submission
            .rejected_before_adoption("native-original-1", REJECTED_BEFORE_ADOPTION)
            .is_err()
    );
}

#[test]
fn retirement_without_tool_calls_and_lost_ack_are_idempotent_and_root_bound() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    let submission = submit(&state, &caller, &registration);
    let payload = released(&submission, "retired", root());
    let expected = json!({"released": true, "loan_id": registration.loan_id});
    for _ in 0..2 {
        assert_eq!(
            submission
                .host_call(
                    &submission.parent_request_id(),
                    HOST_OPERATION,
                    payload.clone(),
                    |_| panic!("no execute on retirement")
                )
                .expect("same retirement proof"),
            expected
        );
    }
    let mut forged = payload;
    forged["root"]["root_execution_id"] = json!("different-root");
    assert!(
        submission
            .host_call(
                &submission.parent_request_id(),
                HOST_OPERATION,
                forged,
                |_| panic!("no execute")
            )
            .is_err()
    );
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    assert!(submission.tool_loan().is_err());
}

#[test]
fn unused_release_is_native_caller_bound_and_cannot_release_an_admission_pending_task() {
    let state = DesktopPrivateToolState::new();
    let caller = caller("instance-a");
    let (registration, releases) = register(&state, &caller);
    assert!(
        state
            .release_unsubmitted(&super::tests::caller("instance-b"), &registration.loan_id)
            .is_err()
    );
    state
        .release_unsubmitted(&caller, &registration.loan_id)
        .expect("never submitted owner");
    assert_eq!(releases.load(Ordering::SeqCst), 1);
    let (pending, pending_releases) = register(&state, &caller);
    let _submission = submit(&state, &caller, &pending);
    assert!(
        state
            .release_unsubmitted(&caller, &pending.loan_id)
            .is_err()
    );
    assert_eq!(pending_releases.load(Ordering::SeqCst), 0);
}

#[test]
fn private_envelope_validation_does_not_accept_unknown_authority_fields_or_queue_ack() {
    assert!(PreparedPrivateToolPackages::from_sidecar_response(json!({"accepted": true})).is_err());
    let response = json!({"schema_version": "1.0", "declaration_sha256": "a".repeat(64),
        "packages": [{"prepared_package": "caller-metadata"}], "bindings": [],
        "authorized": true});
    assert!(PreparedPrivateToolPackages::from_sidecar_response(response).is_err());
    assert!(
        serde_json::from_value::<HostCall>(json!({"kind": "release", "loan_id": "loan-a",
        "reason": "cancelled", "root": null}))
        .is_err()
    );
}
