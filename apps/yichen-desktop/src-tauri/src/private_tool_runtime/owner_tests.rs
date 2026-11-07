use super::*;
use crate::component_user_data::loan::tests::NativeFixture;
use crate::component_user_data::loan::{
    ComponentUserDataLoanResourceDeclaration, ComponentUserDataLoanResourceKind,
};
use yichen_contracts::ComponentInstanceControlAction;

pub(super) const STORE: &str = "native-owner-test/store";
pub(super) const RESOURCE_REF: &str = "owner:state";
pub(super) const EXECUTION: &str =
    "task:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn declaration() -> PrivateToolOwnerHandoffDeclaration {
    PrivateToolOwnerHandoffDeclaration {
        target_ref: "native-target:one".to_owned(),
        target: json!({"version":1,"source_sha256":"a".repeat(64),"target":"original-target"}),
    }
}

pub(super) fn registered(
    fixture: &NativeFixture,
    state: &DesktopPrivateToolState,
    key: &str,
) -> (PrivateToolSubmission, Arc<RuntimeLoan>) {
    registered_at_store(fixture, state, key, STORE)
}

pub(super) fn registered_at_store(
    fixture: &NativeFixture,
    state: &DesktopPrivateToolState,
    key: &str,
    store: &str,
) -> (PrivateToolSubmission, Arc<RuntimeLoan>) {
    registered_at_store_with_session(fixture, state, key, store, None)
}

pub(super) fn registered_at_store_with_session(
    fixture: &NativeFixture,
    state: &DesktopPrivateToolState,
    key: &str,
    store: &str,
    session: Option<NativeWorkbenchSession>,
) -> (PrivateToolSubmission, Arc<RuntimeLoan>) {
    let scope = &fixture.scope;
    let binding = fixture
        .components
        .with_authorized_standard_task_scope(
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            &scope.native.owner_person_id,
            &scope.native.native_principal_id,
            &scope.native.personal_workspace_id,
            None,
            Ok,
        )
        .expect("original Active submit/producer grant");
    let mut caller = AuthorizedPrivateToolCaller::component_with_binding(
        scope,
        &fixture.instance.component_id,
        &fixture.instance.instance_id,
        binding,
    )
    .unwrap();
    if let Some(session) = session {
        caller = caller.with_workbench_session(scope, session).unwrap();
    }
    let registration = state
        .register_prepared_for_request_with_resources(
            caller.clone(),
            key,
            "port:native-owner-test",
            key,
            json!({"task":key}),
            super::super::tests::prepared(),
            |loan_id| {
                let resource = ComponentUserDataLoanResourceDeclaration {
                    resource_ref: RESOURCE_REF.to_owned(),
                    kind: ComponentUserDataLoanResourceKind::Directory,
                    relative_path: store.to_owned(),
                    operations: vec![
                        ComponentUserDataLoanOperation::Read,
                        ComponentUserDataLoanOperation::List,
                        ComponentUserDataLoanOperation::AtomicReplace,
                        ComponentUserDataLoanOperation::Delete,
                    ],
                    delivery_read_paths: vec![],
                };
                Ok(RuntimeResourceHoldings {
                    owner: Some(ComponentUserDataOwnerLoan::capture(
                        &fixture.user_data,
                        &fixture.components,
                        scope,
                        &fixture.instance.component_id,
                        &fixture.instance.instance_id,
                        loan_id,
                        vec![resource],
                    )?),
                    owner_handoff: Some(declaration()),
                    ..RuntimeResourceHoldings::default()
                })
            },
        )
        .expect("capture original owner capabilities");
    let submission = state
        .begin_submission(
            &caller,
            &registration.loan_id,
            &format!("native-request:{key}"),
            "port:native-owner-test",
            key,
        )
        .unwrap();
    submission
        .bind_original_task(
            &json!({"operation":"llm.task.submit","task_port_ref":"port:native-owner-test",
        "caller_idempotency_key":key,"external_task_ref":null}),
        )
        .unwrap();
    submission
        .observe_original_submit_response(
            &json!({"schema_version":"2.0","operation":"llm.task.submit.result",
        "caller_idempotency_key":key,"admitted":true,"execution_ref":EXECUTION}),
        )
        .unwrap();
    let loan = state.loan(&registration.loan_id).unwrap();
    (submission, loan)
}

#[cfg(windows)]
#[test]
fn actual_session_exit_revokes_owner_proofs_without_losing_saved_bytes() {
    let fixture = NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let state = DesktopPrivateToolState::new();
    let (_submission, loan) = registered_at_store_with_session(
        &fixture,
        &state,
        "owner-real-session",
        STORE,
        Some(process.session()),
    );
    observe(&state, &loan);
    let proof = state
        .owner_proof(
            &loan,
            PrivateToolOwnerHandoffAccessKind::Write,
            RESOURCE_REF,
            &format!("{STORE}/kept.bin"),
            "real-owner-write",
        )
        .unwrap();
    let owner = loan.resources.lock().unwrap().owner.clone().unwrap();
    let access = owner
        .authorize_owner_access(
            &proof,
            ComponentUserDataLoanOperation::AtomicReplace,
            RESOURCE_REF,
            &format!("{STORE}/kept.bin"),
        )
        .unwrap();
    owner
        .atomic_replace(
            &fixture.identity,
            &fixture.components,
            &access,
            b"retained original bytes",
        )
        .unwrap();
    process.restart();
    assert!(matches!(
        proof.require_current_session(),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    assert!(
        owner
            .atomic_replace(
                &fixture.identity,
                &fixture.components,
                &access,
                b"must not publish"
            )
            .is_err()
    );
    let path = fixture
        .data_root()
        .join("data/identities")
        .join(&fixture.scope.native.owner_person_id)
        .join("component-user-data")
        .join(&fixture.instance.component_id)
        .join(format!("{STORE}/kept.bin"));
    assert_eq!(std::fs::read(path).unwrap(), b"retained original bytes");
    assert!(matches!(
        state.owner_loan(
            &CapturedOwner::from(&fixture.scope),
            "main",
            loan.handle.loan_id()
        ),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    assert!(loan.handoff.lifecycle.lock().unwrap().finished.is_none());
}

pub(super) fn observe(state: &DesktopPrivateToolState, loan: &Arc<RuntimeLoan>) {
    state.observe_reports(loan, &json!({"schema_version":"2.0","operation":"llm.task.terminal-report.pull.result",
        "reports":[{"schema_version":"terminal-report.v1","execution_ref":EXECUTION,
            "task_port_ref":"port:native-owner-test","external_task_ref":null,"report_ref":"terminal-report:original",
            "report_sha256":"c".repeat(64),"final_record_sha256":"d".repeat(64)}]})).unwrap();
}

pub(super) fn binding() -> Value {
    json!({"schema_version":"1.0","execution_ref":EXECUTION,"task_port_ref":"port:native-owner-test",
        "report_ref":"terminal-report:original","report_sha256":"c".repeat(64),"final_record_sha256":"d".repeat(64),
        "target_ref":declaration().target_ref,"target_sha256":declaration().sha256().unwrap(),"disposition":"accepted"})
}

fn request(
    loan: &RuntimeLoan,
    operation: ComponentUserDataLoanOperation,
    path: &str,
    bytes: Option<Vec<u8>>,
) -> PrivateToolOwnerResourceRequest {
    PrivateToolOwnerResourceRequest {
        contract_version: 1,
        loan_id: loan.handle.loan_id().to_owned(),
        operation,
        resource_ref: RESOURCE_REF.to_owned(),
        relative_path: path.to_owned(),
        bytes,
    }
}

pub(super) fn write_document(
    fixture: &NativeFixture,
    state: &DesktopPrivateToolState,
    loan: &Arc<RuntimeLoan>,
    revision: u64,
    body: &Value,
) -> (String, String) {
    let bytes = serde_json::to_vec(body).unwrap();
    let sha = raw_sha256(&bytes);
    let chunk_path = format!("{STORE}/chunks/{sha}.bin");
    state
        .owner_resource(
            &fixture.identity,
            &fixture.components,
            loan,
            &format!("chunk:{revision}"),
            &request(
                loan,
                ComponentUserDataLoanOperation::AtomicReplace,
                &chunk_path,
                Some(bytes.clone()),
            ),
        )
        .unwrap();
    let unsigned = json!({"format":"yichen-user-data-document","version":1,"revision":revision,
        "sizeBytes":bytes.len(),"sha256":sha,"chunks":[{"sha256":sha,"sizeBytes":bytes.len()}]});
    let checksum = raw_sha256(&serde_json::to_vec(&unsigned).unwrap());
    let mut head = unsigned;
    head["checksum"] = json!(checksum);
    let slot = (revision - 1) % 2;
    state
        .owner_resource(
            &fixture.identity,
            &fixture.components,
            loan,
            &format!("head:{revision}"),
            &request(
                loan,
                ComponentUserDataLoanOperation::AtomicReplace,
                &format!("{STORE}/head-{slot}.json"),
                Some(serde_json::to_vec(&head).unwrap()),
            ),
        )
        .unwrap();
    (sha, chunk_path)
}

pub(super) fn consume_request(
    loan: &RuntimeLoan,
    revision: u64,
    sha: &str,
) -> PrivateToolOwnerConsumeRequest {
    PrivateToolOwnerConsumeRequest {
        contract_version: 1,
        loan_id: loan.handle.loan_id().to_owned(),
        resource_ref: RESOURCE_REF.to_owned(),
        store_relative_path: STORE.to_owned(),
        revision,
        body_sha256: sha.to_owned(),
        binding_pointer: "/handoff".to_owned(),
    }
}

pub(super) fn acknowledge(loan: &RuntimeLoan) -> Value {
    let task = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
        "caller_idempotency_key":"native-ack-key","report_ref":"terminal-report:original","disposition":"accepted","reason":null});
    loan.handoff
        .lifecycle
        .lock()
        .unwrap()
        .acknowledgement_request = Some(task.clone());
    let response = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack.result",
        "caller_idempotency_key":"native-ack-key","report_ref":"terminal-report:original","disposition":"accepted",
        "acknowledged":true,"acknowledged_at_unix_ms":7,"error":null});
    let mut wrong = response.clone();
    wrong["caller_idempotency_key"] = json!("different-key");
    assert!(observe_acknowledgement(loan, &task, &wrong).is_err());
    let mut lost = response.clone();
    lost["acknowledged"] = json!(false);
    lost["acknowledged_at_unix_ms"] = Value::Null;
    lost["error"] = json!({"code":"unavailable"});
    observe_acknowledgement(loan, &task, &lost).unwrap();
    assert!(
        loan.handoff
            .lifecycle
            .lock()
            .unwrap()
            .acknowledgement_response
            .is_none()
    );
    observe_acknowledgement(loan, &task, &response).unwrap();
    observe_acknowledgement(loan, &task, &response).unwrap();
    let mut changed = response.clone();
    changed["acknowledged_at_unix_ms"] = json!(8);
    assert!(observe_acknowledgement(loan, &task, &changed).is_err());
    response
}

pub(super) fn retire(submission: &PrivateToolSubmission) {
    submission.host_call(&submission.parent_request_id(), HOST_OPERATION,
        json!({"kind":"release","loan_id":submission.loan_id(),"reason":"retired",
            "root":{"root_execution_id":"native-root","public_execution_ref":EXECUTION,"external_task_ref":null}}),
        |_| panic!("retirement does not Execute")).unwrap();
}

#[test]
fn owner_real_store_consume_ack_final_write_and_finish_keep_distinct_holders() {
    let fixture = NativeFixture::new();
    let state = DesktopPrivateToolState::new();
    let (submission, loan) = registered(&fixture, &state, "native-owner-success");
    assert!(
        state
            .owner_proof(
                &loan,
                PrivateToolOwnerHandoffAccessKind::Write,
                RESOURCE_REF,
                &format!("{STORE}/head-0.json"),
                "unobserved-report"
            )
            .is_err()
    );
    observe(&state, &loan);
    fixture.control(
        ComponentInstanceControlAction::Suspend,
        fixture.instance.revision,
    );
    let body = json!({"domain":{"value":"original owner state"},"handoff":binding()});
    let (sha, _) = write_document(&fixture, &state, &loan, 1, &body);
    let proposal = consume_request(&loan, 1, &sha);
    let mut wrong = consume_request(&loan, 2, &sha);
    assert!(
        state
            .owner_consume(&fixture.identity, &fixture.components, &loan, &wrong)
            .is_err()
    );
    wrong.revision = 1;
    wrong.binding_pointer = "/domain".to_owned();
    assert!(
        state
            .owner_consume(&fixture.identity, &fixture.components, &loan, &wrong)
            .is_err()
    );
    let receipt = state
        .owner_consume(&fixture.identity, &fixture.components, &loan, &proposal)
        .unwrap();
    assert_eq!(receipt["body_sha256"], sha);
    assert_eq!(
        state
            .owner_consume(&fixture.identity, &fixture.components, &loan, &proposal)
            .unwrap(),
        receipt
    );
    assert!(
        !submission.is_released(),
        "owner consumption does not retire execution tools"
    );
    let delivery = json!({"schema_version":"1.0","consumption_receipt_ref":receipt["receipt_ref"],
        "consumption_receipt_sha256":receipt["receipt_sha256"],"ack_key":"native-ack-key",
        "report_ref":"terminal-report:original","disposition":"accepted","acknowledged_at_unix_ms":7});
    let mut final_body =
        json!({"domain":{"value":"final owner state"},"handoff":binding(),"delivery":delivery});
    let (final_sha, _) = write_document(&fixture, &state, &loan, 2, &final_body);
    let refreshed = state
        .owner_consume(
            &fixture.identity,
            &fixture.components,
            &loan,
            &consume_request(&loan, 2, &final_sha),
        )
        .unwrap();
    assert_eq!(
        refreshed, receipt,
        "new GC confirmation cannot rewrite the first receipt"
    );
    let mut finish = PrivateToolOwnerFinishRequest {
        contract_version: 1,
        loan_id: loan.handle.loan_id().to_owned(),
        resource_ref: RESOURCE_REF.to_owned(),
        store_relative_path: STORE.to_owned(),
        revision: 2,
        body_sha256: final_sha.clone(),
        delivery_pointer: "/delivery".to_owned(),
    };
    assert!(
        state
            .owner_finish(&fixture.identity, &fixture.components, &loan, &finish)
            .is_err(),
        "a persisted delivery assertion is not an original ACK receipt"
    );
    acknowledge(&loan);
    assert!(matches!(
        state.owner_finish(&fixture.identity, &fixture.components, &loan, &finish),
        Err("llm.workbench.private_tool.execution_not_retired")
    ));
    assert!(
        state
            .owner_proof(
                &loan,
                PrivateToolOwnerHandoffAccessKind::Write,
                RESOURCE_REF,
                "a-different-store/state.json",
                "after-ack"
            )
            .is_err()
    );
    retire(&submission);
    assert!(submission.is_released());
    assert!(
        !loan.handoff.lifecycle.lock().unwrap().fully_released,
        "execution retirement is not full handoff"
    );
    final_body["owner_final_state"] = json!("confirmed");
    let (final_sha, _) = write_document(&fixture, &state, &loan, 3, &final_body);
    assert_eq!(
        state
            .owner_consume(
                &fixture.identity,
                &fixture.components,
                &loan,
                &consume_request(&loan, 3, &final_sha)
            )
            .unwrap(),
        receipt
    );
    finish.revision = 3;
    finish.body_sha256 = final_sha;
    let done = state
        .owner_finish(&fixture.identity, &fixture.components, &loan, &finish)
        .unwrap();
    assert_eq!(done["fully_released"], true);
    assert_eq!(
        state
            .owner_finish(&fixture.identity, &fixture.components, &loan, &finish)
            .unwrap(),
        done
    );
    assert!(loan.resources.lock().unwrap().owner.is_none());
    assert!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &loan,
                "after-finish",
                &request(
                    &loan,
                    ComponentUserDataLoanOperation::Read,
                    &format!("{STORE}/head-1.json"),
                    None
                )
            )
            .is_err()
    );
}

#[test]
fn owner_gc_keeps_valid_hash_orphans_and_only_collects_a_verified_superseded_commit() {
    let fixture = NativeFixture::new();
    let state = DesktopPrivateToolState::new();
    let (_, loan) = registered(&fixture, &state, "native-gc-provenance");
    observe(&state, &loan);
    let (first_sha, first_path) = write_document(
        &fixture,
        &state,
        &loan,
        1,
        &json!({"handoff":binding(),"value":1}),
    );
    let first_receipt = state
        .owner_consume(
            &fixture.identity,
            &fixture.components,
            &loan,
            &consume_request(&loan, 1, &first_sha),
        )
        .unwrap();
    let orphan = b"orphan has valid content-addressed bytes but never a committed head".to_vec();
    let orphan_path = format!("{STORE}/chunks/{}.bin", raw_sha256(&orphan));
    state
        .owner_resource(
            &fixture.identity,
            &fixture.components,
            &loan,
            "orphan-write",
            &request(
                &loan,
                ComponentUserDataLoanOperation::AtomicReplace,
                &orphan_path,
                Some(orphan),
            ),
        )
        .unwrap();
    write_document(
        &fixture,
        &state,
        &loan,
        2,
        &json!({"handoff":binding(),"value":2}),
    );
    let (third_sha, _) = write_document(
        &fixture,
        &state,
        &loan,
        3,
        &json!({"handoff":binding(),"value":3}),
    );
    assert_eq!(
        state
            .owner_consume(
                &fixture.identity,
                &fixture.components,
                &loan,
                &consume_request(&loan, 3, &third_sha)
            )
            .unwrap(),
        first_receipt
    );
    assert!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &loan,
                "deny-unknown-orphan",
                &request(
                    &loan,
                    ComponentUserDataLoanOperation::Delete,
                    &orphan_path,
                    None
                )
            )
            .is_err()
    );
    let removed = state
        .owner_resource(
            &fixture.identity,
            &fixture.components,
            &loan,
            "old-committed-chunk",
            &request(
                &loan,
                ComponentUserDataLoanOperation::Delete,
                &first_path,
                None,
            ),
        )
        .unwrap();
    assert_eq!(removed["applied"], true);
    assert_eq!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &loan,
                "old-committed-chunk",
                &request(
                    &loan,
                    ComponentUserDataLoanOperation::Delete,
                    &first_path,
                    None
                )
            )
            .unwrap(),
        removed
    );
    assert!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &loan,
                "current-chunk",
                &request(
                    &loan,
                    ComponentUserDataLoanOperation::Delete,
                    &format!("{STORE}/chunks/{third_sha}.bin"),
                    None
                )
            )
            .is_err()
    );
    assert!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &loan,
                "read-unknown-orphan",
                &request(
                    &loan,
                    ComponentUserDataLoanOperation::Read,
                    &orphan_path,
                    None
                )
            )
            .unwrap()["bytes"]
            .is_array()
    );
}

#[test]
fn owner_scope_report_and_unknown_write_failures_cannot_become_a_finish_or_peer_gc() {
    let fixture = NativeFixture::new();
    let state = DesktopPrivateToolState::new();
    let (_, loan) = registered(&fixture, &state, "native-owner-unknown");
    observe(&state, &loan);
    let owner = CapturedOwner::from(&fixture.scope);
    assert!(
        state
            .owner_loan(
                &CapturedOwner {
                    epoch: "other-epoch".to_owned(),
                    ..owner.clone()
                },
                "main",
                loan.handle.loan_id()
            )
            .is_err()
    );
    assert!(
        state
            .owner_loan(&owner, "other-window", loan.handle.loan_id())
            .is_err()
    );
    let (first_sha, first_path) = write_document(
        &fixture,
        &state,
        &loan,
        1,
        &json!({"handoff":binding(),"value":1}),
    );
    state
        .owner_consume(
            &fixture.identity,
            &fixture.components,
            &loan,
            &consume_request(&loan, 1, &first_sha),
        )
        .unwrap();
    write_document(
        &fixture,
        &state,
        &loan,
        2,
        &json!({"handoff":binding(),"value":2}),
    );
    let (third_sha, _) = write_document(
        &fixture,
        &state,
        &loan,
        3,
        &json!({"handoff":binding(),"value":3}),
    );
    state
        .owner_consume(
            &fixture.identity,
            &fixture.components,
            &loan,
            &consume_request(&loan, 3, &third_sha),
        )
        .unwrap();
    let (_, peer) = registered(&fixture, &state, "native-peer-unknown");
    observe(&state, &peer);
    // This is a real original-capability filesystem failure, not a forged flag.
    let bad = request(
        &peer,
        ComponentUserDataLoanOperation::AtomicReplace,
        &format!("{STORE}/chunks"),
        Some(b"cannot replace directory".to_vec()),
    );
    assert!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &peer,
                "uncertain-owner-write",
                &bad
            )
            .is_err()
    );
    assert_eq!(
        state.owner_resource(
            &fixture.identity,
            &fixture.components,
            &peer,
            "uncertain-owner-write",
            &bad
        ),
        Err(UNKNOWN_WRITE)
    );
    assert!(
        state
            .owner_resource(
                &fixture.identity,
                &fixture.components,
                &loan,
                "gc-blocked-by-peer-unknown",
                &request(
                    &loan,
                    ComponentUserDataLoanOperation::Delete,
                    &first_path,
                    None
                )
            )
            .is_err()
    );
    assert!(loan.handoff.lifecycle.lock().unwrap().finished.is_none());
}

#[test]
fn owner_seal_checks_the_actual_saved_report_target_and_common_disposition() {
    let fixture = NativeFixture::new();
    let state = DesktopPrivateToolState::new();
    let (_, loan) = registered(&fixture, &state, "native-owner-binding-mismatch");
    observe(&state, &loan);
    for (offset, (field, value)) in [
        ("execution_ref", json!("task:another")),
        ("report_sha256", json!("f".repeat(64))),
        ("target_ref", json!("successor-target")),
        ("target_sha256", json!("e".repeat(64))),
        ("disposition", json!("quarantined")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut wrong = binding();
        wrong[field] = value;
        let revision = offset as u64 + 1;
        let (sha, _) = write_document(&fixture, &state, &loan, revision, &json!({"handoff":wrong}));
        assert!(
            state
                .owner_consume(
                    &fixture.identity,
                    &fixture.components,
                    &loan,
                    &consume_request(&loan, revision, &sha)
                )
                .is_err()
        );
        assert!(loan.handoff.lifecycle.lock().unwrap().consumption.is_none());
    }
    let mut dropped = binding();
    dropped["disposition"] = json!("dropped");
    let (sha, _) = write_document(&fixture, &state, &loan, 6, &json!({"handoff":dropped}));
    assert_eq!(
        state
            .owner_consume(
                &fixture.identity,
                &fixture.components,
                &loan,
                &consume_request(&loan, 6, &sha)
            )
            .unwrap()["binding"]["disposition"],
        "dropped"
    );
}
