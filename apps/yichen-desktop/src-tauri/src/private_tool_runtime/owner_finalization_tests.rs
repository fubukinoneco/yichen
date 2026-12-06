use super::super::tests as existing;
use super::*;
use crate::component_user_data::loan::tests::NativeFixture;

struct Ready {
    fixture: NativeFixture,
    state: DesktopPrivateToolState,
    loan: Arc<RuntimeLoan>,
    body: Value,
    finish: PrivateToolOwnerFinishRequest,
}

fn ready() -> Ready {
    ready_with_session(NativeFixture::new(), None)
}

fn ready_with_session(fixture: NativeFixture, session: Option<NativeWorkbenchSession>) -> Ready {
    let state = DesktopPrivateToolState::new();
    let (submission, loan) = existing::registered_at_store_with_session(
        &fixture,
        &state,
        "durable-finalization",
        existing::STORE,
        session,
    );
    existing::observe(&state, &loan);
    let (sha, _) = existing::write_document(
        &fixture,
        &state,
        &loan,
        1,
        &json!({"handoff":existing::binding()}),
    );
    let receipt = state
        .owner_consume(
            &fixture.identity,
            &fixture.components,
            &loan,
            &existing::consume_request(&loan, 1, &sha),
        )
        .unwrap();
    let response = existing::acknowledge(&loan);
    let request = loan
        .handoff
        .lifecycle
        .lock()
        .unwrap()
        .acknowledgement_request
        .clone()
        .unwrap();
    let body = json!({"handoff":existing::binding(),"consumption":receipt,
        "acknowledgement":{"request":request,"response":response},
        "delivery":{"schema_version":"1.0","consumption_receipt_ref":receipt["receipt_ref"],
            "consumption_receipt_sha256":receipt["receipt_sha256"],"ack_key":"native-ack-key",
            "report_ref":"terminal-report:original","disposition":"accepted","acknowledged_at_unix_ms":7}});
    let (sha, _) = existing::write_document(&fixture, &state, &loan, 2, &body);
    state
        .owner_consume(
            &fixture.identity,
            &fixture.components,
            &loan,
            &existing::consume_request(&loan, 2, &sha),
        )
        .unwrap();
    existing::retire(&submission);
    let finish = PrivateToolOwnerFinishRequest {
        contract_version: 1,
        loan_id: loan.handle.loan_id().to_owned(),
        resource_ref: existing::RESOURCE_REF.to_owned(),
        store_relative_path: existing::STORE.to_owned(),
        revision: 2,
        body_sha256: sha,
        delivery_pointer: "/delivery".to_owned(),
    };
    Ready {
        fixture,
        state,
        loan,
        body,
        finish,
    }
}

#[cfg(windows)]
#[test]
fn actual_session_change_does_not_turn_a_durable_business_record_into_a_live_finalization_grant() {
    let fixture = NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let session = process.session();
    let ready = ready_with_session(fixture, Some(session));
    let finished = ready
        .state
        .owner_finish(
            &ready.fixture.identity,
            &ready.fixture.components,
            &ready.loan,
            &ready.finish,
        )
        .unwrap();
    let proof = ready
        .loan
        .handoff
        .lifecycle
        .lock()
        .unwrap()
        .finalization
        .clone()
        .unwrap();
    assert_eq!(
        finished["business_finalization"]["runtime_release"],
        "unattested"
    );
    process.restart();
    assert!(matches!(
        proof.require_current_session(),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    assert!(matches!(
        ready.state.owner_loan(
            &CapturedOwner::from(&ready.fixture.scope),
            "main",
            ready.loan.handle.loan_id()
        ),
        Err("llm.workbench.task_interrupted_by_restart")
    ));
    let path = ready
        .fixture
        .data_root()
        .join("data/identities")
        .join(&ready.fixture.scope.native.owner_person_id)
        .join("component-user-data")
        .join(&ready.fixture.instance.component_id)
        .join(
            ready.body["consumption"]["finalization"]["relative_path"]
                .as_str()
                .unwrap(),
        );
    let stored = OwnerBusinessFinalization::from_bytes(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(stored).unwrap(),
        finished["business_finalization"]
    );
}

#[test]
fn durable_record_precedes_cap_drop_and_never_claims_runtime_release() {
    let ready = ready();
    let result = ready
        .state
        .owner_finish(
            &ready.fixture.identity,
            &ready.fixture.components,
            &ready.loan,
            &ready.finish,
        )
        .unwrap();
    assert_eq!(result["fully_released"], true);
    let record = &result["business_finalization"];
    assert_eq!(record["state"], RECORD_STATE);
    assert_eq!(record["runtime_release"], "unattested");
    assert!(record.get("fully_released").is_none());
    assert!(ready.loan.resources.lock().unwrap().owner.is_none());
    let path = ready
        .fixture
        .data_root()
        .join("data")
        .join("identities")
        .join(&ready.fixture.scope.native.owner_person_id)
        .join("component-user-data")
        .join(&ready.fixture.instance.component_id)
        .join(
            ready.body["consumption"]["finalization"]["relative_path"]
                .as_str()
                .unwrap(),
        );
    let bytes = std::fs::read(path).unwrap();
    let actual = OwnerBusinessFinalization::from_bytes(&bytes).unwrap();
    assert_eq!(serde_json::to_value(&actual).unwrap(), *record);
    assert_eq!(
        ready
            .state
            .owner_finish(
                &ready.fixture.identity,
                &ready.fixture.components,
                &ready.loan,
                &ready.finish
            )
            .unwrap(),
        result
    );
    let owner = CapturedOwner {
        epoch: "later-session-not-a-grant".to_owned(),
        ..CapturedOwner::from(&ready.fixture.scope)
    };
    assert!(
        ready
            .state
            .owner_loan(&owner, "main", ready.loan.handle.loan_id())
            .is_err(),
        "saved historical business data cannot reconstruct an old grant"
    );
}

#[test]
fn interrupted_unknown_material_does_not_block_a_fresh_loan_namespace() {
    let ready = ready();
    let failed = PrivateToolOwnerResourceRequest {
        contract_version: 1,
        loan_id: ready.loan.handle.loan_id().to_owned(),
        operation: ComponentUserDataLoanOperation::AtomicReplace,
        resource_ref: existing::RESOURCE_REF.to_owned(),
        relative_path: format!("{}/chunks", existing::STORE),
        bytes: Some(b"cannot replace directory".to_vec()),
    };
    assert!(
        ready
            .state
            .owner_resource(
                &ready.fixture.identity,
                &ready.fixture.components,
                &ready.loan,
                "old-unknown-file-operation",
                &failed
            )
            .is_err()
    );
    assert!(
        ready
            .loan
            .handoff
            .lifecycle
            .lock()
            .unwrap()
            .writes
            .values()
            .any(|write| write.state == WriteState::Unknown)
    );
    let (_submission, fresh) = existing::registered_at_store(
        &ready.fixture,
        &ready.state,
        "fresh-after-interruption",
        "fresh-owner-task/store",
    );
    existing::observe(&ready.state, &fresh);
    let fresh_write = PrivateToolOwnerResourceRequest {
        contract_version: 1,
        loan_id: fresh.handle.loan_id().to_owned(),
        operation: ComponentUserDataLoanOperation::AtomicReplace,
        resource_ref: existing::RESOURCE_REF.to_owned(),
        relative_path: "fresh-owner-task/store/result.json".to_owned(),
        bytes: Some(b"fresh namespace output".to_vec()),
    };
    assert_eq!(
        ready
            .state
            .owner_resource(
                &ready.fixture.identity,
                &ready.fixture.components,
                &fresh,
                "fresh-file-operation",
                &fresh_write
            )
            .unwrap()["applied"],
        true
    );
    let read = PrivateToolOwnerResourceRequest {
        operation: ComponentUserDataLoanOperation::Read,
        bytes: None,
        ..fresh_write
    };
    let output = ready
        .state
        .owner_resource(
            &ready.fixture.identity,
            &ready.fixture.components,
            &fresh,
            "fresh-readback",
            &read,
        )
        .unwrap();
    assert_eq!(output["bytes"], json!(b"fresh namespace output".to_vec()));
    assert!(
        ready
            .loan
            .handoff
            .lifecycle
            .lock()
            .unwrap()
            .writes
            .values()
            .any(|write| write.state == WriteState::Unknown),
        "new work does not erase or resolve old uncertain bytes"
    );
}

#[test]
fn historical_record_validation_cannot_be_used_as_a_release_or_future_codec() {
    let ready = ready();
    let result = ready
        .state
        .owner_finish(
            &ready.fixture.identity,
            &ready.fixture.components,
            &ready.loan,
            &ready.finish,
        )
        .unwrap();
    let mut record = result["business_finalization"].clone();
    record["fully_released"] = json!(true);
    assert!(OwnerBusinessFinalization::from_bytes(&serde_json::to_vec(&record).unwrap()).is_err());
    record = result["business_finalization"].clone();
    record["version"] = json!(2);
    assert!(OwnerBusinessFinalization::from_bytes(&serde_json::to_vec(&record).unwrap()).is_err());
    record = result["business_finalization"].clone();
    record["consumption_receipt"]["binding"]["target_ref"] = json!("forged-target");
    assert!(OwnerBusinessFinalization::from_bytes(&serde_json::to_vec(&record).unwrap()).is_err());
}
