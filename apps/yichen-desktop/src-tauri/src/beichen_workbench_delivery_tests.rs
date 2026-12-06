use super::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture(name: &str) -> (PathBuf, DeliveryStore, DeliveryBinding) {
    let path = std::env::temp_dir().join(format!(
        "beichen-v2-{name}-{}-{}.sqlite3",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("expected a value in test fixture")
            .as_nanos()
    ));
    let mut store = DeliveryStore::open(&path).expect("expected a value in test fixture");
    let binding=store.bind("person-a","workspace-a",BindingRequest {
        call_id:format!("call_{}", "1".repeat(32)),owner_run_id:"run-owner".into(),
        logical_work_thread_ref:json!({"logical_work_thread_id":"thread-one"}),
        task_summary:"Fill the authorized target and check it".into(),display_name:Some("review".into()),
        business_target_ref:Some("file:target-one".into()),
    },json!({"source_adapter":"qq","source_instance_id":"qq-main","actor_external_id":"one","session_id":"group-one"})).expect("expected a value in test fixture");
    (path, store, binding)
}

fn report(binding: &DeliveryBinding, disposition: &str) -> Value {
    json!({"execution_ref":"task:one","report_ref":"terminal-report:one",
        "external_task_ref":binding.external_task_ref,"terminal_disposition":disposition,
        "result_summary":"Bounded report", "finalized_at_unix_ms":1000,
        "report_sha256":"Workbench-only metadata", "internal_models":["must not enter event"]})
}

#[test]
fn sequence_skill_scope_is_only_from_the_exact_original_preparation() {
    let (path, mut store, binding) = fixture("sequence-skill-scope");
    let mut prepared: PreparedSubmission = serde_json::from_value(json!({
        "runtime_instance_ref": "original:1", "business_request": {},
        "task": {
            "operation": "llm.task.submit", "task_port_ref": "port:llm-workbench-beichen-v2",
            "external_task_ref": binding.external_task_ref, "caller_idempotency_key": binding.caller_idempotency_key,
        },
        "inputs": [],
    })).unwrap();
    assert!(prepared.sequence_skill_scope("person-a", "workspace-a").is_none());
    prepared.sequence_skill_identity = Some(PreparedTaskSkillIdentity {
        subject_id: "native-person-a".to_owned(), identity_epoch: "original-login".to_owned(),
    });
    let scope = prepared.sequence_skill_scope("person-a", "workspace-a").unwrap();
    assert!(!DeliveryStore::check_prepared_skill_scope(&path, &scope, false));
    store.save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared).unwrap();
    assert!(store.get_binding_execution("person-a", "workspace-a", &binding.local_task_id).unwrap().1.is_none());
    // The accepted Workbench owner may start before the submitting side has its receipt.
    assert!(DeliveryStore::check_prepared_skill_scope(&path, &scope, false));
    for wrong in [
        BeichenTaskSkillScope { owner_person_id: "person-b".to_owned(), ..scope.clone() },
        BeichenTaskSkillScope { subject_id: "native-person-b".to_owned(), ..scope.clone() },
        BeichenTaskSkillScope { workspace_id: "workspace-b".to_owned(), ..scope.clone() },
        BeichenTaskSkillScope { identity_epoch: "replacement-login".to_owned(), ..scope.clone() },
        BeichenTaskSkillScope { workbench_worker: "replacement:1".to_owned(), ..scope.clone() },
        BeichenTaskSkillScope { call_id: format!("call_{}", "2".repeat(32)), ..scope.clone() },
    ] {
        assert!(!DeliveryStore::check_prepared_skill_scope(&path, &wrong, false));
    }
    prepared.task["caller_idempotency_key"] = json!("forged");
    assert!(prepared.sequence_skill_scope("person-a", "workspace-a").is_none());
    store.reject_submission(&binding, "synthetic_known_rejection").unwrap();
    assert!(!DeliveryStore::check_prepared_skill_scope(&path, &scope, false));
    assert!(DeliveryStore::check_prepared_skill_scope(&path, &scope, true));
    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn delivery_binding_retries_preserve_identity_without_task_hashes() {
    let (_path, mut store, binding) = fixture("binding");
    // An invocation rejected before preparation never became a submitted task.
    assert!(store.scopes("person-a").expect("expected a value in test delivery binding retries preserve identity without task hashes").is_empty());
    assert_eq!(
        store.active_projection("person-a").expect("expected a value in test delivery binding retries preserve identity without task hashes"),
        json!({"tasks":[]})
    );
    let repeated = store
        .bind(
            "person-a",
            "workspace-a",
            binding.request.clone(),
            binding.trusted_context.clone(),
        )
        .expect("expected a value in test delivery binding retries preserve identity without task hashes");
    assert_eq!(repeated, binding);
    assert_eq!(binding.local_task_id, format!("batk_{}", "1".repeat(32)));
    assert_eq!(
        binding.external_task_ref,
        format!("beichen-task:call_{}", "1".repeat(32))
    );
    assert!(local_task_id_for_call("call_1").is_err());
    let mut changed = binding.request.clone();
    changed.task_summary = "Different logical task".into();
    assert_eq!(
        store.bind(
            "person-a",
            "workspace-a",
            changed,
            binding.trusted_context.clone()
        ),
        Err("beichen.workbench.binding_conflict")
    );
    assert!(
        store
            .get_binding_execution("person-b", "workspace-a", &binding.local_task_id)
            .is_err()
    );
    assert!(
        store
            .get_binding_execution("person-a", "workspace-b", &binding.local_task_id)
            .is_err()
    );
}

#[test]
fn execution_binding_has_an_exact_read_only_scope_lookup() {
    let (path, mut store, binding) = fixture("read-only-execution-binding");
    let execution_ref = format!("task:{}", "a".repeat(64));
    store
        .bind_execution_reference(
            "person-a",
            "workspace-a",
            &execution_ref,
            &binding.external_task_ref,
        )
        .expect("bind execution");
    drop(store);

    let mut read_only = DeliveryStore::open_read_only(&path).expect("open read only");
    assert_eq!(
        read_only
            .binding_for_execution("person-a", "workspace-a", &execution_ref)
            .expect("exact binding"),
        binding
    );
    assert_eq!(
        read_only.binding_for_execution("person-b", "workspace-a", &execution_ref),
        Err("beichen.workbench.binding_not_found")
    );
    assert_eq!(
        read_only.binding_for_execution("person-a", "workspace-b", &execution_ref),
        Err("beichen.workbench.binding_not_found")
    );
    assert!(
        read_only
            .bind_execution_reference(
                "person-a",
                "workspace-a",
                &format!("task:{}", "b".repeat(64)),
                &binding.external_task_ref,
            )
            .is_err(),
        "read-only diagnostic store must reject writes"
    );
    drop(read_only);
    let _ = std::fs::remove_file(&path);
    assert!(matches!(
        DeliveryStore::open_read_only(&path),
        Err("beichen.workbench.binding_not_found")
    ));
}

#[test]
fn existing_delivery_schema_migrates_without_rewriting_report_or_ack_state() {
    let (_fixture_path, _fixture_store, binding) = fixture("schema-binding");
    let path = std::env::temp_dir().join(format!(
        "beichen-v2-old-schema-{}-{}.sqlite3",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state")
            .as_nanos()
    ));
    let connection = Connection::open(&path).expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
    connection
        .execute_batch(
            "CREATE TABLE workbench_deliveries (
               person_id TEXT NOT NULL, workspace_id TEXT NOT NULL,
               local_task_id TEXT NOT NULL, external_task_ref TEXT NOT NULL,
               binding_json TEXT NOT NULL, prepared_submission_json TEXT,
               submission_result_json TEXT, submission_retry_at INTEGER NOT NULL DEFAULT 0,
               execution_ref TEXT, report_ref TEXT,
               report_json TEXT, feedback_saved INTEGER NOT NULL DEFAULT 0,
               acknowledged INTEGER NOT NULL DEFAULT 0,
               submission_rejected INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(person_id, workspace_id, local_task_id),
               UNIQUE(person_id, workspace_id, report_ref)
             );",
        )
        .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
    connection
        .execute(
            "INSERT INTO workbench_deliveries(
                person_id,workspace_id,local_task_id,external_task_ref,binding_json,
                execution_ref,report_ref,report_json,feedback_saved,acknowledged
             ) VALUES(?1,?2,?3,?4,?5,'task:old','terminal-report:old','{}',1,1)",
            params![
                binding.person_id,
                binding.workspace_id,
                binding.local_task_id,
                binding.external_task_ref,
                serde_json::to_string(&binding).expect("expected a value in test existing delivery schema migrates without rewriting report or ack state")
            ],
        )
        .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
    drop(connection);

    let read_only = DeliveryStore::open_read_only(&path).expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
    assert_eq!(
        read_only.active_projection("person-a"),
        Err(STORAGE),
        "an unmigrated read-only store must fail closed, not project zero activity"
    );
    drop(read_only);

    let migrated = DeliveryStore::open(&path).expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
    let columns = {
        let mut statement = migrated
            .0
            .prepare("PRAGMA table_info(workbench_deliveries)")
            .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
        statement
            .query_map([], |row| row.get::<_, String>(1))
            .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state")
            .collect::<Result<Vec<_>, _>>()
            .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state")
    };
    assert!(columns.iter().any(|name| name == "ack_transport_retired"));
    let state: (String, String, bool, bool) = migrated
        .0
        .query_row(
            "SELECT report_ref,report_json,acknowledged,ack_transport_retired
             FROM workbench_deliveries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
    assert_eq!(
        state,
        ("terminal-report:old".into(), "{}".into(), true, false)
    );
    drop(migrated);
    // Opening an already migrated store is idempotent.
    DeliveryStore::open(&path).expect("expected a value in test existing delivery schema migrates without rewriting report or ack state");
}

#[test]
fn shared_inbox_recovers_lost_submit_response_and_all_four_terminal_states() {
    for disposition in ["completed", "failed", "blocked", "cancelled"] {
        let (_path, mut store, binding) = fixture(disposition);
        let report = report(&binding, disposition);
        let reads = Cell::new(0);
        let publishes = Cell::new(0);
        let acks = Cell::new(0);
        deliver_report(
            &mut store,
            "person-a",
            "workspace-a",
            &report,
            |target| {
                assert_eq!(target, "file:target-one");
                reads.set(reads.get() + 1);
                Ok(())
            },
            |_, payload| {
                assert_eq!(payload["terminal_disposition"], disposition);
                assert_eq!(payload["business_target_ref"], "file:target-one");
                assert_eq!(payload["owner_run_id"], binding.request.owner_run_id);
                assert_eq!(
                    payload["logical_work_thread_ref"],
                    binding.request.logical_work_thread_ref
                );
                assert!(payload.get("report_sha256").is_none());
                assert!(payload.get("internal_models").is_none());
                assert!(payload.get("reply_target").is_none());
                publishes.set(publishes.get() + 1);
                Ok(())
            },
            |ack| {
                assert_eq!(ack["disposition"], "accepted");
                acks.set(acks.get() + 1);
                Ok(())
            },
        )
        .expect("expected a value in test shared inbox recovers lost submit response and all four terminal states");
        assert_eq!(reads.get(), usize::from(disposition == "completed"));
        assert_eq!(publishes.get(), 1);
        assert_eq!(acks.get(), 1);
        assert_eq!(
            store
                .get_binding_execution("person-a", "workspace-a", &binding.local_task_id)
                .expect("expected a value in test shared inbox recovers lost submit response and all four terminal states")
                .1
                .as_deref(),
            Some("task:one")
        );
        assert!(store.scopes("person-a").expect("expected a value in test shared inbox recovers lost submit response and all four terminal states").is_empty());
    }
}

#[test]
fn target_or_local_save_failure_never_acknowledges_report() {
    let (_path, mut store, binding) = fixture("failed-read");
    let report = report(&binding, "completed");
    assert_eq!(
        deliver_report(
            &mut store,
            "person-a",
            "workspace-a",
            &report,
            |_| Err("target_unavailable"),
            |_, _| panic!("must not publish"),
            |_| panic!("must not ACK")
        ),
        Err("target_unavailable")
    );
    assert!(
        !store
            .feedback_saved(&binding, "terminal-report:one")
            .expect(
                "expected a value in test target or local save failure never acknowledges report"
            )
    );
    assert_eq!(
        deliver_report(
            &mut store,
            "person-a",
            "workspace-a",
            &report,
            |_| Ok(()),
            |_, _| Err("local_save_failed"),
            |_| panic!("must not ACK")
        ),
        Err("local_save_failed")
    );
    assert!(
        !store
            .feedback_saved(&binding, "terminal-report:one")
            .expect(
                "expected a value in test target or local save failure never acknowledges report"
            )
    );
}

#[test]
fn observed_delivery_stages_follow_durable_boundaries_and_never_ack_after_failure() {
    let (_path, mut store, binding) = fixture("observed-observe-failure");
    let report = self::report(&binding, "completed");
    let events = RefCell::new(Vec::new());
    assert_eq!(
        deliver_report_observed(
            &mut store,
            DeliveryReportInput {
                person: "person-a",
                workspace: "workspace-a",
                report: &report,
            },
            |_| Err("beichen.workbench.binding_not_found"),
            |_, _| panic!("must not publish after observe failure"),
            |_| panic!("must not ACK after observe failure"),
            |stage, result| events.borrow_mut().push((stage, result)),
        ),
        Err("beichen.workbench.binding_not_found")
    );
    assert_eq!(
        &*events.borrow(),
        &[(
            (DeliveryReportStage::Observe),
            Err("beichen.workbench.binding_not_found")
        )]
    );

    let (_path, mut store, binding) = fixture("observed-publish-failure");
    let report = self::report(&binding, "completed");
    let events = RefCell::new(Vec::new());
    let calls = RefCell::new(Vec::new());
    assert_eq!(
        deliver_report_observed(
            &mut store,
            DeliveryReportInput {
                person: "person-a",
                workspace: "workspace-a",
                report: &report,
            },
            |_| {
                calls.borrow_mut().push("observe");
                Ok(())
            },
            |_, _| {
                calls.borrow_mut().push("publish");
                Err("beichen.request_timed_out")
            },
            |_| {
                calls.borrow_mut().push("ack");
                Ok(())
            },
            |stage, result| events.borrow_mut().push((stage, result)),
        ),
        Err("beichen.request_timed_out")
    );
    assert_eq!(&*calls.borrow(), &["observe", "publish"]);
    assert_eq!(
        &*events.borrow(),
        &[
            (DeliveryReportStage::Observe, Ok(())),
            (
                DeliveryReportStage::Publish,
                Err("beichen.request_timed_out")
            ),
        ]
    );
    assert!(
        !store
            .feedback_saved(&binding, "terminal-report:one")
            .expect("expected a value in test observed delivery stages follow durable boundaries and never ack after failure")
    );

    let (_path, mut store, binding) = fixture("observed-ack-failure");
    let report = self::report(&binding, "failed");
    let events = RefCell::new(Vec::new());
    assert_eq!(
        deliver_report_observed(
            &mut store,
            DeliveryReportInput {
                person: "person-a",
                workspace: "workspace-a",
                report: &report,
            },
            |_| panic!("failed task has no target read"),
            |_, _| Ok(()),
            |_| Err("beichen.workbench.ack_unavailable"),
            |stage, result| events.borrow_mut().push((stage, result)),
        ),
        Err("beichen.workbench.ack_unavailable")
    );
    assert_eq!(
        &*events.borrow(),
        &[
            (DeliveryReportStage::Observe, Ok(())),
            (DeliveryReportStage::Publish, Ok(())),
            (
                DeliveryReportStage::Ack,
                Err("beichen.workbench.ack_unavailable")
            ),
        ]
    );
    assert!(
        store
            .feedback_saved(&binding, "terminal-report:one")
            .expect("expected a value in test observed delivery stages follow durable boundaries and never ack after failure")
    );
    assert_eq!(
        store
            .pending_acknowledgements("person-a", "workspace-a")
            .expect("expected a value in test observed delivery stages follow durable boundaries and never ack after failure")
            .len(),
        1
    );
}

#[test]
fn pending_ack_probe_separates_prepare_row_decode_and_json_without_extra_reads() {
    for (label, mutation, expected) in [
        (
            "prepare",
            "DROP TABLE workbench_deliveries",
            DeliveryProbeStep::PendingAckPrepare,
        ),
        (
            "rows",
            "UPDATE workbench_deliveries SET report_json=x'ff'",
            DeliveryProbeStep::PendingAckRows,
        ),
        (
            "json",
            "UPDATE workbench_deliveries SET report_json='not-json'",
            DeliveryProbeStep::PendingAckJson,
        ),
    ] {
        let (_path, mut store, binding) = fixture(label);
        let report = report(&binding, "completed");
        store.observe("person-a", "workspace-a", &report).expect("expected a value in test pending ack probe separates prepare row decode and json without extra reads");
        store
            .mark_feedback(&binding, "terminal-report:one")
            .expect("expected a value in test pending ack probe separates prepare row decode and json without extra reads");
        store.0.execute(mutation, []).expect("expected a value in test pending ack probe separates prepare row decode and json without extra reads");
        let mut events = Vec::new();
        let result = store.pending_acknowledgements_observed(
            "person-a",
            "workspace-a",
            &mut |step, outcome, code| events.push((step, outcome, code)),
        );
        assert_eq!(result, Err(STORAGE));
        assert_eq!(events.last(), Some(&(expected, "failed", Some(STORAGE))));
        assert_eq!(
            events
                .iter()
                .filter(|(_, outcome, _)| *outcome == "failed")
                .count(),
            1
        );
        assert_eq!(
            store.pending_acknowledgements("person-a", "workspace-a"),
            result
        );
    }
}

#[test]
fn delivery_probe_keeps_transport_ack_distinct_from_local_durability() {
    for fail_ack in [false, true] {
        let (_path, mut store, binding) = fixture("split-ack-probe");
        let report = report(&binding, "completed");
        let mut probes = Vec::new();
        let mut stages = Vec::new();
        let result = deliver_report_probed(
            &mut store,
            DeliveryReportInput {
                person: "person-a",
                workspace: "workspace-a",
                report: &report,
            },
            |_| Ok(()),
            |_, _| Ok(()),
            |_| {
                if fail_ack {
                    Err("beichen.workbench.ack_unavailable")
                } else {
                    Ok(())
                }
            },
            |stage, outcome| stages.push((stage, outcome)),
            &mut |step, outcome, code| probes.push((step, outcome, code)),
        );
        assert!(
            store
                .feedback_saved(&binding, "terminal-report:one")
                .expect("expected a value in test delivery probe keeps transport ack distinct from local durability")
        );
        assert!(probes.contains(&(DeliveryProbeStep::PersistFeedback, "succeeded", None)));
        if fail_ack {
            assert_eq!(result, Err("beichen.workbench.ack_unavailable"));
            assert_eq!(
                probes.last(),
                Some(&(
                    DeliveryProbeStep::AckTransport,
                    "failed",
                    Some("beichen.workbench.ack_unavailable")
                ))
            );
            assert!(
                !probes
                    .iter()
                    .any(|(step, _, _)| *step == DeliveryProbeStep::PersistAck)
            );
            assert_eq!(
                store
                    .pending_acknowledgements("person-a", "workspace-a")
                    .expect("expected a value in test delivery probe keeps transport ack distinct from local durability")
                    .len(),
                1
            );
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!(
                probes.last(),
                Some(&(DeliveryProbeStep::PersistAck, "succeeded", None))
            );
            assert!(
                store
                    .pending_acknowledgements("person-a", "workspace-a")
                    .expect("expected a value in test delivery probe keeps transport ack distinct from local durability")
                    .is_empty()
            );
        }
        assert_eq!(stages.len(), 3);
        assert_eq!(stages.last().expect("expected a value in test delivery probe keeps transport ack distinct from local durability").0, DeliveryReportStage::Ack);
        for pair in probes.chunks_exact(2) {
            assert_eq!(pair[0].0, pair[1].0);
            assert_eq!(pair[0].1, "begin");
            assert!(matches!(pair[1].1, "succeeded" | "failed"));
        }
    }
}

#[test]
fn restart_after_lost_ack_reuses_same_key_without_duplicate_feedback() {
    let (path, mut store, binding) = fixture("lost-ack");
    let report = report(&binding, "completed");
    let ack_key = std::cell::RefCell::new(String::new());
    assert_eq!(
        deliver_report(
            &mut store,
            "person-a",
            "workspace-a",
            &report,
            |_| Ok(()),
            |_, _| Ok(()),
            |ack| {
                *ack_key.borrow_mut() = ack["caller_idempotency_key"].as_str().expect("expected a value in test restart after lost ack reuses same key without duplicate feedback").to_owned();
                Err("transport_unknown")
            }
        ),
        Err("transport_unknown")
    );
    drop(store);
    let mut store = DeliveryStore::open(&path).expect("expected a value in test restart after lost ack reuses same key without duplicate feedback");
    // A committed remote ACK is absent from the next remote pull. Recover it
    // from the local outbox instead, exactly as the shared runtime consumer does.
    let pending = store
        .pending_acknowledgements("person-a", "workspace-a")
        .expect("expected a value in test restart after lost ack reuses same key without duplicate feedback");
    assert_eq!(pending.len(), 1);
    deliver_report(
        &mut store,
        "person-a",
        "workspace-a",
        &pending[0],
        |_| panic!("target already read"),
        |_, _| panic!("feedback already durable"),
        |ack| {
            assert_eq!(ack["caller_idempotency_key"], *ack_key.borrow());
            Ok(())
        },
    )
    .expect("expected a value in test restart after lost ack reuses same key without duplicate feedback");
    // A duplicate wake-up after acknowledgement also cannot create a second local event.
    deliver_report(
        &mut store,
        "person-a",
        "workspace-a",
        &report,
        |_| panic!("duplicate read"),
        |_, _| panic!("duplicate feedback"),
        |_| Ok(()),
    )
    .expect("expected a value in test restart after lost ack reuses same key without duplicate feedback");
}

#[test]
fn wrong_report_correlation_does_not_overwrite_binding() {
    let (_path, mut store, binding) = fixture("wrong-report");
    let original = report(&binding, "completed");
    store
        .observe("person-a", "workspace-a", &original)
        .expect("expected a value in test wrong report correlation does not overwrite binding");
    let mut other = original.clone();
    other["execution_ref"] = json!("task:other");
    assert_eq!(
        store.observe("person-a", "workspace-a", &other),
        Err("beichen.workbench.binding_conflict")
    );
    assert!(
        store
            .observe("person-a", "workspace-other", &original)
            .is_err()
    );
    other = original;
    other["terminal_disposition"] = json!("waiting_for_beichen");
    assert_eq!(
        store.observe("person-a", "workspace-a", &other),
        Err(INVALID)
    );
}

#[test]
fn rejected_submission_is_not_an_active_execution_or_an_acknowledgement() {
    let (_path, mut store, binding) = fixture("rejected");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("manager-1:1".to_owned()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test rejected submission is not an active execution or an acknowledgement");
    store.record_admission("person-a","workspace-a",&binding.local_task_id,
        Some("manager-1:1"),
        &json!({"admitted":false,"retryable":false,"caller_idempotency_key":binding.caller_idempotency_key})).expect("expected a value in test rejected submission is not an active execution or an acknowledgement");
    assert_eq!(store.scopes("person-a").expect("expected a value in test rejected submission is not an active execution or an acknowledgement"), vec!["workspace-a"]);
    let notices = store
        .pending_submission_rejections("person-a", "workspace-a")
        .expect("expected a value in test rejected submission is not an active execution or an acknowledgement");
    assert_eq!(notices.len(), 1);
    assert!(notices[0].1.get("execution_ref").is_none());
    store.mark_submission_rejection_delivered(&binding).expect("expected a value in test rejected submission is not an active execution or an acknowledgement");
    assert!(store.scopes("person-a").expect("expected a value in test rejected submission is not an active execution or an acknowledgement").is_empty());
    assert_eq!(
        store
            .get_binding_execution("person-a", "workspace-a", &binding.local_task_id)
            .expect("expected a value in test rejected submission is not an active execution or an acknowledgement")
            .1,
        None
    );
    let acked: bool = store
        .0
        .query_row("SELECT acknowledged FROM workbench_deliveries", [], |row| {
            row.get(0)
        })
        .expect("expected a value in test rejected submission is not an active execution or an acknowledgement");
    assert!(!acked);
}

#[test]
fn r22_delivered_rejection_without_report_does_not_poison_same_scope_ack_scan() {
    let (_path, mut store, rejected) = fixture("rejection-with-later-active-task");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("manager-1:1".to_owned()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"rejected task"}),
        task: json!({}),
        inputs: vec![],
    };
    store
        .save_prepared_submission(
            "person-a",
            "workspace-a",
            &rejected.local_task_id,
            &prepared,
        )
        .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan");
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &rejected.local_task_id,
            Some("manager-1:1"),
            &json!({"admitted":false,"retryable":false,
                "caller_idempotency_key":rejected.caller_idempotency_key}),
        )
        .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan");
    store
        .mark_submission_rejection_delivered(&rejected)
        .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan");
    assert!(store.scopes("person-a").expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan").is_empty());

    let mut request = rejected.request.clone();
    request.call_id = format!("call_{}", "2".repeat(32));
    request.task_summary = "A later task in the same delivery scope".to_owned();
    let active = store
        .bind(
            "person-a",
            "workspace-a",
            request,
            rejected.trusted_context.clone(),
        )
        .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan");
    store
        .save_prepared_submission("person-a", "workspace-a", &active.local_task_id, &prepared)
        .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan");
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &active.local_task_id,
            Some("manager-1:1"),
            &json!({"admitted":true,"execution_ref":"task:later",
                "caller_idempotency_key":active.caller_idempotency_key}),
        )
        .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan");
    assert_eq!(
        store.scopes("person-a").expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan"),
        vec!["workspace-a".to_owned()]
    );
    assert!(
        store
            .pending_acknowledgements("person-a", "workspace-a")
            .expect("expected a value in test r22 delivered rejection without report does not poison same scope ack scan")
            .is_empty()
    );
}

#[test]
fn frozen_submission_preserves_original_instance_and_input_references() {
    let (path, mut store, binding) = fixture("frozen-submit");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("manager-1:1".to_owned()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"Read the supplied file", "task_file_refs":["source:one"]}),
        task: json!({"caller_idempotency_key":binding.caller_idempotency_key,
            "task_files":[{"file_ref":"file:frozen-one", "sha256":"1".repeat(64)}]}),
        inputs: vec![PreparedTaskInput {
            public_ref: "file:frozen-one".into(),
            kind: "task_file".into(),
            path: path.with_extension("input"),
            sha256: "1".repeat(64),
            size_bytes: 12,
            media_type: "text/plain".into(),
            display_name: "input.txt".into(),
        }],
    };
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test frozen submission preserves original instance and input references");
    drop(store);
    let mut store = DeliveryStore::open(&path).expect("expected a value in test frozen submission preserves original instance and input references");
    assert_eq!(
        store
            .get_prepared_submission("person-a", "workspace-a", &binding.local_task_id)
            .expect("expected a value in test frozen submission preserves original instance and input references"),
        Some(prepared.clone())
    );
    let mut retry = prepared.clone();
    retry.task["task_files"][0]["file_ref"] = json!("file:must-not-replace-frozen-reference");
    assert_eq!(
        store
            .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &retry)
            .expect("expected a value in test frozen submission preserves original instance and input references"),
        prepared
    );
    retry.business_request["goal"] = json!("Different task");
    assert!(
        store
            .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &retry)
            .is_err()
    );
    assert!(
        store
            .get_prepared_submission("person-other", "workspace-a", &binding.local_task_id)
            .is_err()
    );
}

#[test]
fn r21_interrupted_execution_fails_once_without_touching_received_reports() {
    let (_path, mut store, binding) = fixture("restart-interruption");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &json!({"admitted":true,"execution_ref":"task:old",
            "caller_idempotency_key":binding.caller_idempotency_key}),
        )
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    assert!(
        store
            .stale_execution_bindings("person-a", "workspace-a", "original:1")
            .expect("expected a value in test r21 interrupted execution fails once without touching received reports")
            .is_empty()
    );
    assert!(
        store
            .stale_execution_bindings("person-b", "workspace-a", "original:2")
            .expect("expected a value in test r21 interrupted execution fails once without touching received reports")
            .is_empty()
    );
    assert_eq!(
        store
            .stale_execution_bindings("person-a", "workspace-a", "original:2")
            .expect("expected a value in test r21 interrupted execution fails once without touching received reports")
            .len(),
        1
    );
    store
        .reject_interrupted_execution(&binding, "task:old", Some("original:1"))
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    let notices = store
        .pending_submission_rejections("person-a", "workspace-a")
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].1["failure_summary"],
        "llm.workbench.task_interrupted_by_restart"
    );
    assert!(
        store
            .stale_execution_bindings("person-a", "workspace-a", "original:2")
            .expect("expected a value in test r21 interrupted execution fails once without touching received reports")
            .is_empty()
    );
    store.mark_submission_rejection_delivered(&binding).expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    assert!(store.scopes("person-a").expect("expected a value in test r21 interrupted execution fails once without touching received reports").is_empty());

    let (_path, mut store, binding) = fixture("already-received");
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &json!({"admitted":true,"execution_ref":"task:old",
                "caller_idempotency_key":binding.caller_idempotency_key}),
        )
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    store.0.execute("UPDATE workbench_deliveries SET report_ref='received',report_json='{}',feedback_saved=1", []).expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    store
        .reject_interrupted_execution(&binding, "task:old", Some("original:1"))
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    assert!(
        store
            .pending_submission_rejections("person-a", "workspace-a")
            .expect("expected a value in test r21 interrupted execution fails once without touching received reports")
            .is_empty()
    );
    let retained: String = store
        .0
        .query_row("SELECT report_json FROM workbench_deliveries", [], |row| {
            row.get(0)
        })
        .expect("expected a value in test r21 interrupted execution fails once without touching received reports");
    assert_eq!(retained, "{}");
}

#[test]
fn r21_late_admission_cannot_reverse_an_interruption_rejection() {
    let (path, mut submitter, binding) = fixture("late-admission-after-interruption");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    submitter
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect(
            "expected a value in test r21 late admission cannot reverse an interruption rejection",
        );
    let admitted = json!({"admitted":true,"execution_ref":"task:old",
        "caller_idempotency_key":binding.caller_idempotency_key});
    submitter
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &admitted,
        )
        .expect(
            "expected a value in test r21 late admission cannot reverse an interruption rejection",
        );
    // A duplicate response is idempotent until another terminal transition wins.
    submitter
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &admitted,
        )
        .expect(
            "expected a value in test r21 late admission cannot reverse an interruption rejection",
        );

    let mut supervisor = DeliveryStore::open(&path).expect(
        "expected a value in test r21 late admission cannot reverse an interruption rejection",
    );
    let stale = supervisor
        .stale_execution_bindings("person-a", "workspace-a", "replacement:1")
        .expect(
            "expected a value in test r21 late admission cannot reverse an interruption rejection",
        );
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].1, "task:old");
    assert_eq!(stale[0].2.as_deref(), Some("original:1"));
    supervisor
        .reject_interrupted_execution(&stale[0].0, &stale[0].1, stale[0].2.as_deref())
        .expect(
            "expected a value in test r21 late admission cannot reverse an interruption rejection",
        );

    assert_eq!(
        submitter.record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &admitted,
        ),
        Err("beichen.workbench.binding_conflict")
    );
    let state: (String, bool, Option<String>) = submitter
        .0
        .query_row(
            "SELECT execution_ref,submission_rejected,report_ref FROM workbench_deliveries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect(
            "expected a value in test r21 late admission cannot reverse an interruption rejection",
        );
    assert_eq!(state, ("task:old".into(), true, None));
}

#[test]
fn replacement_worker_settles_old_tasks_locally_and_preserves_same_instance() {
    let (_path, mut store, binding) = fixture("local-instance-retirement");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    store.save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared).unwrap();
    store.record_admission("person-a", "workspace-a", &binding.local_task_id,
        Some("original:1"), &json!({"admitted":true,"execution_ref":"task:old",
            "caller_idempotency_key":binding.caller_idempotency_key})).unwrap();
    store.retire_stale_executions("person-a", "workspace-a", "original:1").unwrap();
    assert!(store.pending_submission_rejections("person-a", "workspace-a").unwrap().is_empty());
    store.retire_stale_executions("person-b", "workspace-a", "replacement:1").unwrap();
    assert!(store.pending_submission_rejections("person-a", "workspace-a").unwrap().is_empty());
    store.retire_stale_executions("person-a", "workspace-a", "replacement:1").unwrap();
    store.retire_stale_executions("person-a", "workspace-a", "replacement:1").unwrap();
    let notices = store.pending_submission_rejections("person-a", "workspace-a").unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].1["failure_summary"], "llm.workbench.task_interrupted_by_restart");
}

#[test]
fn r21_received_terminal_report_wins_over_a_stale_interruption_candidate() {
    let (path, mut reporter, binding) = fixture("report-before-interruption-cas");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    reporter
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");
    reporter
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &json!({"admitted":true,"execution_ref":"task:old",
                "caller_idempotency_key":binding.caller_idempotency_key}),
        )
        .expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");

    let mut supervisor = DeliveryStore::open(&path).expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");
    let stale = supervisor
        .stale_execution_bindings("person-a", "workspace-a", "replacement:1")
        .expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");
    assert_eq!(stale.len(), 1);
    let terminal = json!({"execution_ref":"task:old","report_ref":"terminal-report:old",
        "external_task_ref":binding.external_task_ref,"terminal_disposition":"completed",
        "result_summary":"done"});
    reporter
        .observe("person-a", "workspace-a", &terminal)
        .expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");

    supervisor
        .reject_interrupted_execution(&stale[0].0, &stale[0].1, stale[0].2.as_deref())
        .expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");
    let state: (String, bool, String) = supervisor
        .0
        .query_row(
            "SELECT execution_ref,submission_rejected,report_ref FROM workbench_deliveries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("expected a value in test r21 received terminal report wins over a stale interruption candidate");
    assert_eq!(
        state,
        ("task:old".into(), false, "terminal-report:old".into())
    );
}

#[test]
fn r21_interruption_rejection_wins_before_a_late_terminal_report() {
    let (path, mut reporter, binding) = fixture("interruption-before-report");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    reporter
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    reporter
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &json!({"admitted":true,"execution_ref":"task:old",
                "caller_idempotency_key":binding.caller_idempotency_key}),
        )
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    let mut supervisor = DeliveryStore::open(&path).expect(
        "expected a value in test r21 interruption rejection wins before a late terminal report",
    );
    supervisor
        .reject_interrupted_execution(&binding, "task:old", Some("original:1"))
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    assert_eq!(
        reporter.bind_execution_reference(
            "person-a",
            "workspace-a",
            "task:old",
            &binding.external_task_ref,
        ),
        Err("beichen.workbench.binding_conflict")
    );

    let terminal = json!({"execution_ref":"task:old","report_ref":"terminal-report:late",
        "external_task_ref":binding.external_task_ref,"terminal_disposition":"completed",
        "result_summary":"late result"});
    let publishes = Cell::new(0);
    let acknowledgements = Cell::new(0);
    assert_eq!(
        deliver_report(
            &mut reporter,
            "person-a",
            "workspace-a",
            &terminal,
            |_| Ok(()),
            |_, _| {
                publishes.set(publishes.get() + 1);
                Ok(())
            },
            |_| {
                acknowledgements.set(acknowledgements.get() + 1);
                Ok(())
            },
        ),
        Err("beichen.workbench.submission_rejection_pending")
    );
    assert_eq!(publishes.get(), 0);
    assert_eq!(acknowledgements.get(), 0);
    let before_failure_delivery: (bool, bool, bool, String) = reporter
        .0
        .query_row(
            "SELECT submission_rejected,feedback_saved,acknowledged,report_ref
             FROM workbench_deliveries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    assert_eq!(
        before_failure_delivery,
        (true, false, false, "terminal-report:late".into())
    );

    supervisor
        .mark_submission_rejection_delivered(&binding)
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    assert_eq!(
        supervisor.scopes("person-a").expect(
            "expected a value in test r21 interruption rejection wins before a late terminal report"
        ),
        vec!["workspace-a".to_owned()]
    );
    let pending = supervisor
        .pending_acknowledgements("person-a", "workspace-a")
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["report_ref"], "terminal-report:late");
    deliver_report(
        &mut reporter,
        "person-a",
        "workspace-a",
        &terminal,
        |_| Ok(()),
        |_, _| {
            publishes.set(publishes.get() + 1);
            Ok(())
        },
        |_| {
            acknowledgements.set(acknowledgements.get() + 1);
            Ok(())
        },
    )
    .expect(
        "expected a value in test r21 interruption rejection wins before a late terminal report",
    );
    assert_eq!(publishes.get(), 0);
    assert_eq!(acknowledgements.get(), 1);
    let final_state: (bool, bool, bool, String) = reporter
        .0
        .query_row(
            "SELECT submission_rejected,feedback_saved,acknowledged,report_json
             FROM workbench_deliveries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("expected a value in test r21 interruption rejection wins before a late terminal report");
    assert!(final_state.0);
    assert!(final_state.1);
    assert!(final_state.2);
    assert!(final_state.3.contains("terminal-report:late"));
    assert!(reporter.scopes("person-a").expect("expected a value in test r21 interruption rejection wins before a late terminal report").is_empty());
}

#[test]
fn r21_cross_instance_ack_is_retired_without_claiming_a_remote_ack() {
    let (_path, mut store, binding) = fixture("cross-instance-ack-retirement");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &json!({"admitted":true,"execution_ref":"task:old",
                "caller_idempotency_key":binding.caller_idempotency_key}),
        )
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    let terminal = json!({"execution_ref":"task:old","report_ref":"terminal-report:old",
        "external_task_ref":binding.external_task_ref,"terminal_disposition":"completed",
        "result_summary":"already delivered"});
    store.observe("person-a", "workspace-a", &terminal).expect(
        "expected a value in test r21 cross instance ack is retired without claiming a remote ack",
    );
    store
        .retire_stale_acknowledgements("person-a", "workspace-a", "replacement:1")
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    let retired_before_feedback: bool = store
        .0
        .query_row(
            "SELECT ack_transport_retired FROM workbench_deliveries",
            [],
            |row| row.get(0),
        )
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    assert!(!retired_before_feedback);
    store.mark_feedback(&binding, "terminal-report:old").expect(
        "expected a value in test r21 cross instance ack is retired without claiming a remote ack",
    );

    store
        .retire_stale_acknowledgements("person-a", "workspace-a", "original:1")
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    assert_eq!(
        store
            .pending_acknowledgements("person-a", "workspace-a")
            .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack")
            .len(),
        1
    );
    store
        .retire_stale_acknowledgements("person-a", "workspace-a", "replacement:1")
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    assert!(
        store
            .pending_acknowledgements("person-a", "workspace-a")
            .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack")
            .is_empty()
    );
    assert!(store.scopes("person-a").expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack").is_empty());
    assert_eq!(
        store.mark_acknowledged(&binding, "terminal-report:old"),
        Err(INVALID)
    );
    let state: (String, bool, bool, bool) = store
        .0
        .query_row(
            "SELECT report_json,feedback_saved,acknowledged,ack_transport_retired
             FROM workbench_deliveries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
    assert!(state.0.contains("terminal-report:old"));
    assert!(state.1);
    assert!(!state.2);
    assert!(state.3);
    store
        .retire_ack_transport(&binding, "terminal-report:old", Some("original:1"))
        .expect("expected a value in test r21 cross instance ack is retired without claiming a remote ack");
}

#[test]
fn r21_admission_and_interruption_require_the_frozen_instance_and_execution() {
    let (_path, mut store, binding) = fixture("frozen-admission-cas");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("original:1".into()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"task"}),
        task: json!({}),
        inputs: vec![],
    };
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test r21 admission and interruption require the frozen instance and execution");
    let admitted = json!({"admitted":true,"execution_ref":"task:old",
        "caller_idempotency_key":binding.caller_idempotency_key});
    assert_eq!(
        store.record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("replacement:1"),
            &admitted,
        ),
        Err("beichen.workbench.binding_conflict")
    );
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("original:1"),
            &admitted,
        )
        .expect("expected a value in test r21 admission and interruption require the frozen instance and execution");
    assert_eq!(
        store.reject_interrupted_execution(&binding, "task:other", Some("original:1")),
        Err("beichen.workbench.binding_conflict")
    );
    assert_eq!(
        store.reject_interrupted_execution(&binding, "task:old", Some("replacement:1")),
        Err("beichen.workbench.binding_conflict")
    );
    let rejected: bool = store
        .0
        .query_row(
            "SELECT submission_rejected FROM workbench_deliveries",
            [],
            |row| row.get(0),
        )
        .expect("expected a value in test r21 admission and interruption require the frozen instance and execution");
    assert!(!rejected);
}

#[test]
fn r21_legacy_submission_has_no_implicit_new_runtime_binding() {
    let prepared: PreparedSubmission = serde_json::from_value(json!({
        "business_request":{},"task":{},"inputs":[],
    }))
    .expect("expected a value in test r21 legacy submission has no implicit new runtime binding");
    assert!(prepared.runtime_instance_ref.is_none());
}

#[test]
fn pending_submission_uses_frozen_payload_and_respects_admission_retry_time() {
    let (path, mut store, binding) = fixture("pending-submit");
    let prepared = PreparedSubmission {
        runtime_instance_ref: Some("manager-1:1".to_owned()),
        sequence_skill_identity: None,
        business_request: json!({"goal":"One complete task"}),
        task: json!({"caller_idempotency_key":binding.caller_idempotency_key,"goal":"One complete task"}),
        inputs: vec![],
    };
    store
        .save_prepared_submission("person-a", "workspace-a", &binding.local_task_id, &prepared)
        .expect("expected a value in test pending submission uses frozen payload and respects admission retry time");
    assert!(
        store
            .due_submissions("person-a", "workspace-a")
            .expect("expected a value in test pending submission uses frozen payload and respects admission retry time")
            .is_empty()
    );
    let mut result = json!({"caller_idempotency_key":binding.caller_idempotency_key,
        "admitted":false,"retryable":true,"retry_after_unix_ms":0});
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("manager-1:1"),
            &result,
        )
        .expect("expected a value in test pending submission uses frozen payload and respects admission retry time");
    drop(store);
    let mut store = DeliveryStore::open(&path).expect("expected a value in test pending submission uses frozen payload and respects admission retry time");
    assert_eq!(
        store.due_submissions("person-a", "workspace-a").expect("expected a value in test pending submission uses frozen payload and respects admission retry time"),
        vec![(binding.clone(), prepared)]
    );
    assert!(
        store
            .due_submissions("person-other", "workspace-a")
            .expect("expected a value in test pending submission uses frozen payload and respects admission retry time")
            .is_empty()
    );
    assert!(
        store
            .pending_submission_rejections("person-a", "workspace-a")
            .expect("expected a value in test pending submission uses frozen payload and respects admission retry time")
            .is_empty()
    );
    store.defer_submission(&binding).expect("expected a value in test pending submission uses frozen payload and respects admission retry time");
    assert!(
        store
            .due_submissions("person-a", "workspace-a")
            .expect("expected a value in test pending submission uses frozen payload and respects admission retry time")
            .is_empty()
    );
    result["admitted"] = json!(true);
    result["execution_ref"] = json!("task:admitted-once");
    store
        .record_admission(
            "person-a",
            "workspace-a",
            &binding.local_task_id,
            Some("manager-1:1"),
            &result,
        )
        .expect("expected a value in test pending submission uses frozen payload and respects admission retry time");
    assert!(
        store
            .due_submissions("person-a", "workspace-a")
            .expect("expected a value in test pending submission uses frozen payload and respects admission retry time")
            .is_empty()
    );
    // A stale refusal cannot overwrite an already correlated execution.
    store.reject_submission(&binding, "late error").expect("expected a value in test pending submission uses frozen payload and respects admission retry time");
    assert!(
        store
            .pending_submission_rejections("person-a", "workspace-a")
            .expect("expected a value in test pending submission uses frozen payload and respects admission retry time")
            .is_empty()
    );
}
