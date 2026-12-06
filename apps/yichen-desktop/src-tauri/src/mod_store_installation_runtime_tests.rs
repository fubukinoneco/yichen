use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, mpsc};
use std::time::Duration;

fn caller() -> OriginalReviewCaller {
    OriginalReviewCaller {
        epoch: "native-epoch.original".to_owned(),
        native: AuthenticatedNativeIdentityContext {
            owner_person_id: "person.original".to_owned(),
            native_principal_id: "principal.original".to_owned(),
            device_id: "device.original".to_owned(),
            account_name: "owner".to_owned(),
            display_name: "Original owner".to_owned(),
            personal_workspace_id: "workspace.original".to_owned(),
        },
        identity_public_key: "a".repeat(64),
        device_public_key: "b".repeat(64),
        workspace_database_key: "database.original".to_owned(),
    }
}

// Registry-only ownership handles. These tests do not simulate a workbench,
// manufacture Task admission, start the app or connect to a database.
struct OwnedHandle {
    original_store: Arc<()>,
    session_current: AtomicBool,
}

fn retain(
    registry: &ReviewRegistry<OwnedHandle>,
    owner: &OriginalReviewCaller,
    pending: &str,
    run_ref: &str,
) -> Arc<RetainedReview<OwnedHandle>> {
    registry
        .capture(owner, pending, || {
            Ok((
                run_ref.to_owned(),
                OwnedHandle {
                    original_store: Arc::new(()),
                    session_current: AtomicBool::new(true),
                },
            ))
        })
        .unwrap()
}

fn session_invalid(handle: &OwnedHandle) -> bool {
    !handle.session_current.load(Ordering::SeqCst)
}

fn prune_invalid(registry: &ReviewRegistry<OwnedHandle>, owner: &OriginalReviewCaller) {
    for entry in registry.invalid_entries(owner, session_invalid).unwrap() {
        registry.remove(&entry).unwrap();
    }
}

#[test]
fn concurrent_same_pending_capture_keeps_one_original_handle() {
    let registry = Arc::new(ReviewRegistry::<usize>::default());
    let owner = caller();
    let entered = Arc::new(Barrier::new(8));
    let calls = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let registry = Arc::clone(&registry);
            let owner = owner.clone();
            let entered = Arc::clone(&entered);
            let calls = Arc::clone(&calls);
            std::thread::spawn(move || {
                entered.wait();
                registry
                    .capture(&owner, "pending.same", || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(("run.same".to_owned(), 1))
                    })
                    .unwrap()
                    .original()
                    .unwrap()
            })
        })
        .collect();
    let originals: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        originals
            .iter()
            .all(|value| Arc::ptr_eq(value, &originals[0]))
    );
    assert_eq!(registry.list(&owner).unwrap().len(), 1);
}

#[test]
fn slow_capture_does_not_block_another_pending_or_existing_run() {
    let registry = Arc::new(ReviewRegistry::<usize>::default());
    let owner = caller();
    let (started, ready) = mpsc::channel();
    let (finish, wait) = mpsc::channel();
    let worker_registry = Arc::clone(&registry);
    let worker_owner = owner.clone();
    let worker = std::thread::spawn(move || {
        worker_registry
            .capture(&worker_owner, "pending.slow", || {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(("run.slow".to_owned(), 1))
            })
            .unwrap()
    });
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    let other = registry
        .capture(&owner, "pending.other", || Ok(("run.other".to_owned(), 2)))
        .unwrap();
    assert!(Arc::ptr_eq(
        &registry.resolve(&owner, "run.other").unwrap(),
        &other
    ));
    assert_eq!(registry.list(&owner).unwrap().len(), 1);
    finish.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(registry.list(&owner).unwrap().len(), 2);
}

#[test]
fn failed_capture_removes_only_its_placeholder_for_a_later_explicit_attempt() {
    let registry = ReviewRegistry::<usize>::default();
    let owner = caller();
    assert_eq!(
        registry
            .capture(&owner, "pending.retry", || Err(
                "llm.workbench.runtime_unavailable"
            ))
            .err(),
        Some("llm.workbench.runtime_unavailable")
    );
    assert!(registry.retained.lock().unwrap().is_empty());
    let original = registry
        .capture(&owner, "pending.retry", || Ok(("run.first".to_owned(), 1)))
        .unwrap();
    registry.remove(&original).unwrap();
    let replacement = registry
        .capture(&owner, "pending.retry", || Ok(("run.second".to_owned(), 2)))
        .unwrap();
    registry.remove(&original).unwrap();
    assert!(Arc::ptr_eq(
        &registry.resolve(&owner, "run.second").unwrap(),
        &replacement
    ));
}

#[test]
fn dropped_view_and_unknown_calls_keep_the_original_handle_and_store() {
    let registry = ReviewRegistry::default();
    let owner = caller();
    let retained = retain(&registry, &owner, "pending.original", "run.original");
    let original = retained.original().unwrap();
    let original_store = Arc::clone(&original.run.original_store);
    drop(retained);
    drop(original);
    for error in [
        "mod_store.runtime_review_preparation_unconfirmed",
        "llm.workbench.private_tool.outcome_unknown",
        "mod_store.runtime_review_not_completed",
        "mod_store.database_uncertain",
    ] {
        let result =
            registry.with_original(&owner, "run.original", session_invalid, |_, captured| {
                assert!(Arc::ptr_eq(&captured.run.original_store, &original_store));
                // Reentrant lookup also proves no map lock spans the callback.
                assert_eq!(registry.list(&owner).unwrap().len(), 1);
                Err::<(), _>(error)
            });
        assert_eq!(result, Err(error));
        assert_eq!(registry.list(&owner).unwrap().len(), 1);
    }
}

#[test]
fn every_original_native_identity_dimension_and_database_key_are_bound() {
    let registry = ReviewRegistry::default();
    let owner = caller();
    retain(&registry, &owner, "pending.bound", "run.bound");
    for mutation in 0..10 {
        let mut other = owner.clone();
        match mutation {
            0 => other.epoch.push_str(".new"),
            1 => other.native.owner_person_id.push_str(".new"),
            2 => other.native.native_principal_id.push_str(".new"),
            3 => other.native.device_id.push_str(".new"),
            4 => other.native.account_name.push_str(".new"),
            5 => other.native.display_name.push_str(".new"),
            6 => other.native.personal_workspace_id.push_str(".new"),
            7 => other.identity_public_key = "c".repeat(64),
            8 => other.device_public_key = "d".repeat(64),
            9 => other.workspace_database_key.push_str(".new"),
            _ => unreachable!(),
        }
        let calls = AtomicUsize::new(0);
        assert_eq!(
            registry.with_original(&other, "run.bound", session_invalid, |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            Err(DENIED)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(registry.list(&other).unwrap().is_empty());
    }
    assert_eq!(registry.list(&owner).unwrap().len(), 1);
}

#[test]
fn original_session_invalidation_retires_only_that_handle_without_replaying() {
    let registry = ReviewRegistry::default();
    let owner = caller();
    let interrupted = retain(&registry, &owner, "pending.old", "run.old");
    retain(&registry, &owner, "pending.live", "run.live");
    interrupted
        .original()
        .unwrap()
        .run
        .session_current
        .store(false, Ordering::SeqCst);
    let calls = AtomicUsize::new(0);
    assert_eq!(
        registry.with_original(&owner, "run.old", session_invalid, |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>("llm.workbench.task_interrupted_by_restart")
        }),
        Err("llm.workbench.task_interrupted_by_restart")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(registry.resolve(&owner, "run.old").err(), Some(NOT_FOUND));
    assert_eq!(registry.list(&owner).unwrap()[0].run_ref, "run.live");
    prune_invalid(&registry, &owner);
    assert_eq!(registry.list(&owner).unwrap().len(), 1);
    let mut new_identity = owner.clone();
    new_identity.epoch.push_str(".new");
    prune_invalid(&registry, &new_identity);
    assert!(registry.retained.lock().unwrap().is_empty());
}

#[test]
fn released_handles_leave_no_accumulating_history_or_capacity_charge() {
    let registry = ReviewRegistry::default();
    let owner = caller();
    for index in 0..64 {
        let retained = retain(
            &registry,
            &owner,
            &format!("pending.{index}"),
            &format!("run.{index}"),
        );
        for released in [false, true] {
            registry
                .with_original(
                    &owner,
                    &format!("run.{index}"),
                    session_invalid,
                    |entry, _| {
                        if released {
                            registry.remove(entry)?;
                        }
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(registry.list(&owner).unwrap().len(), usize::from(!released));
        }
        assert!(retained.original().is_ok());
    }
    assert!(registry.retained.lock().unwrap().is_empty());
}

fn envelope<T>(command: &str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(
        TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef").unwrap(),
        "command.review-01",
        command,
        payload,
    )
    .unwrap()
}

#[test]
fn commands_require_a_verified_main_renderer_current_envelope_and_exact_version() {
    let request = envelope(
        LIST_COMMAND,
        ModStoreReviewListCommand {
            contract_version: 1,
        },
    );
    assert!(validate_request(&request, LIST_COMMAND, 1, true).is_ok());
    assert_eq!(
        validate_request(&request, LIST_COMMAND, 1, false),
        Err("mod_store.local_review_window_required")
    );
    assert_eq!(
        validate_request(&request, GET_COMMAND, 1, true),
        Err(INVALID)
    );
    assert_eq!(
        validate_request(&request, LIST_COMMAND, 2, true),
        Err(INVALID)
    );
    let mut invalid = request;
    invalid.command_id.clear();
    assert_eq!(
        validate_request(&invalid, LIST_COMMAND, 1, true),
        Err("desktop.invalid_command_envelope")
    );
}

#[test]
fn payloads_cannot_supply_scope_store_task_loan_or_author_review_material() {
    let capture = json!({"contract_version":1,"pending_id":"pending.original"});
    let run = json!({"contract_version":1,"run_ref":"modstore-review:original"});
    assert!(serde_json::from_value::<ModStoreReviewCaptureCommand>(capture.clone()).is_ok());
    assert!(serde_json::from_value::<ModStoreReviewRunCommand>(run.clone()).is_ok());
    for key in [
        "scope",
        "store",
        "task",
        "loan_id",
        "review_material",
        "execution_ref",
    ] {
        let mut invalid_capture = capture.clone();
        invalid_capture[key] = json!({});
        assert!(serde_json::from_value::<ModStoreReviewCaptureCommand>(invalid_capture).is_err());
        let mut invalid_run = run.clone();
        invalid_run[key] = json!({});
        assert!(serde_json::from_value::<ModStoreReviewRunCommand>(invalid_run).is_err());
    }
    assert!(
        serde_json::from_value::<ModStoreReviewListCommand>(
            json!({"contract_version":1,"scope":{}})
        )
        .is_err()
    );
    assert!(valid_ref("pending.original", 128));
    assert!(valid_ref(
        &format!("modstore-review:{}", "a".repeat(64)),
        192
    ));
    for value in ["", "../pending", " pending", "/pending", "pending\\other"] {
        assert!(!valid_ref(value, 128));
    }
    assert!(!valid_ref(&"p".repeat(129), 128));
    let view = serde_json::to_value(ModStoreReviewRunView {
        run_ref: "run.original".to_owned(),
        pending_id: "pending.original".to_owned(),
    })
    .unwrap();
    assert_eq!(
        view,
        json!({"run_ref":"run.original","pending_id":"pending.original"})
    );
}

#[test]
fn production_caller_uses_the_original_run_and_no_install_or_ai_side_entry() {
    let source = include_str!("mod_store_installation_runtime.rs");
    assert_eq!(source.matches("caller: Webview,").count(), 9);
    assert_eq!(source.matches("is_main_renderer(&caller),").count(), 3);
    assert!(!source.contains("WebviewWindow"));
    let capture = source
        .split("pub(crate) async fn mod_store_runtime_review_capture(")
        .nth(1)
        .unwrap()
        .split("#[tauri::command]")
        .next()
        .unwrap();
    assert!(
        capture.contains("mod_store_for_workspace(captured_host.profile.workspace_database_key())")
    );
    assert!(capture.contains("ModStoreReviewWorkbenchRun::capture("));
    let later_commands = source
        .split("async fn original_run_command")
        .nth(1)
        .unwrap();
    assert!(!later_commands.contains("mod_store_for_workspace("));
    assert!(!later_commands.contains("ModStoreReviewWorkbenchRun::capture("));
    for forbidden in [
        ".import_zip(",
        ".confirm_local(",
        ".activate_confirmed(",
        ".task_request(",
        ".module_task_request(",
        ".standard_request(",
        "BeichenHub",
        "restore_task",
        "resume_task",
        "thread::spawn",
        "loop {",
    ] {
        assert!(
            !source.contains(forbidden),
            "unexpected side entry {forbidden}"
        );
    }
    assert!(source.contains("original.run.prepare()"));
    assert!(source.contains("original.run.submit()"));
    assert!(source.contains("original.run.task_snapshot()"));
    assert!(source.contains("original.run.persist_completed_review_and_release("));
    assert!(source.contains("original.run.release_unsubmitted()?"));
    let cleanup = source
        .split("impl DesktopModStoreInstallationState {")
        .nth(1)
        .unwrap()
        .split("fn capture_native_host(")
        .next()
        .unwrap();
    assert!(cleanup.contains("identity.with_current_interconnect_scope(captured_host, |_|"));
    assert!(
        cleanup.find("let invalid =").unwrap()
            < cleanup.find("with_current_interconnect_scope").unwrap()
    );
    assert!(
        cleanup.find("with_current_interconnect_scope").unwrap()
            < cleanup.find("self.reviews.remove(entry)?").unwrap()
    );
}

#[test]
fn unsuccessful_finish_command_uses_original_owner_gate_and_removes_only_proven_release() {
    let registry = ReviewRegistry::default();
    let owner = caller();
    retain(&registry, &owner, "pending.negative", "run.negative");
    for outcome in [Err("ack.unknown"), Ok(false), Ok(true)] {
        let result = registry.with_original(&owner, "run.negative", session_invalid, |entry, _| {
            let released = outcome?;
            if released {
                registry.remove(entry)?;
            }
            Ok(released)
        });
        assert_eq!(result, outcome);
        assert_eq!(
            registry.list(&owner).unwrap().len(),
            usize::from(outcome != Ok(true))
        );
    }
    let source = include_str!("mod_store_installation_runtime.rs");
    let finish = source
        .split("pub(crate) async fn mod_store_runtime_review_finish_unsuccessful(")
        .nth(1)
        .unwrap()
        .split("// ZIP import")
        .next()
        .unwrap();
    assert!(finish.contains("original_run_command("));
    assert!(finish.contains("FINISH_UNSUCCESSFUL_COMMAND"));
    assert!(finish.contains("original.run.finish_unsuccessful_review()?"));
    assert!(finish.find("if finish.released").unwrap() < finish.find(".remove(retained)").unwrap());
    assert!(!finish.contains(".release_unsubmitted("));
    assert!(!finish.contains(".persist_completed_review"));
    let request = envelope(
        FINISH_UNSUCCESSFUL_COMMAND,
        ModStoreReviewRunCommand {
            contract_version: 1,
            run_ref: "run.negative".to_owned(),
        },
    );
    assert!(validate_request(&request, FINISH_UNSUCCESSFUL_COMMAND, 1, true).is_ok());
    assert_eq!(
        validate_request(&request, FINISH_UNSUCCESSFUL_COMMAND, 1, false),
        Err("mod_store.local_review_window_required")
    );
}
