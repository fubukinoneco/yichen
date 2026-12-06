use super::*;

#[cfg(windows)]
#[test]
fn unknown_task_pin_without_a_binding_retires_only_on_its_real_original_session_proof() {
    let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let session = process.session();
    let owner = RuntimeOwnerIdentity {
        person_id: fixture.scope.native.owner_person_id.clone(),
        workspace_id: fixture.scope.native.personal_workspace_id.clone(),
    };
    let work = Mutex::new(InstanceSourceWork {
        stopping: true,
        pins: BTreeMap::from([
            (
                "unknown-task-pin".into(),
                session.runtime_instance_ref().into(),
            ),
            (
                "other-session-task-pin".into(),
                "other-original-session".into(),
            ),
        ]),
        ordinary_task_sessions: BTreeMap::from([(
            session.runtime_instance_ref().into(),
            session.clone(),
        )]),
    });
    assert!(session.interruption_proof().is_none());
    process.restart();
    let proof = session
        .interruption_proof()
        .expect("native manager retired the actual original generation");
    let wrong_owner = RuntimeOwnerIdentity {
        person_id: "foreign-person".into(),
        ..owner.clone()
    };
    let mut durable_calls = 0;
    assert_eq!(
        retire_interrupted_task_work(&work, &wrong_owner, &session, &proof, || {
            durable_calls += 1;
            Ok(1)
        }),
        Err(MISMATCH)
    );
    assert_eq!(
        retire_interrupted_task_work(&work, &owner, &process.session(), &proof, || {
            durable_calls += 1;
            Ok(1)
        }),
        Err(MISMATCH)
    );
    assert_eq!(
        durable_calls, 0,
        "a mismatched proof cannot enter durable retirement"
    );
    assert_eq!(
        retire_interrupted_task_work(&work, &owner, &session, &proof, || Err(
            "component.source_effect_uncertain"
        )),
        Err("component.source_effect_uncertain")
    );
    assert_eq!(
        work.lock().unwrap().pins.len(),
        2,
        "unknown durable cleanup retains the original local borrow"
    );
    assert_eq!(
        retire_interrupted_task_work(&work, &owner, &session, &proof, || Ok(1)),
        Ok(1)
    );
    let work = work.lock().unwrap();
    assert!(!work.pins.contains_key("unknown-task-pin"));
    assert!(work.pins.contains_key("other-session-task-pin"));
    assert!(
        work.ordinary_task_sessions.is_empty(),
        "settled sessions are not an unbounded history table"
    );
    assert!(
        work.stopping,
        "retirement never reopens new admission or restores a grant"
    );
}

#[cfg(windows)]
#[test]
fn native_drain_retires_an_unknown_pin_after_exit_without_any_further_task_call() {
    let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
    let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
    let session = process.session();
    let owner = RuntimeOwnerIdentity {
        person_id: fixture.scope.native.owner_person_id.clone(),
        workspace_id: fixture.scope.native.personal_workspace_id.clone(),
    };
    let work = Mutex::new(InstanceSourceWork {
        pins: BTreeMap::from([(
            "unknown-admission-pin".into(),
            session.runtime_instance_ref().into(),
        )]),
        ordinary_task_sessions: BTreeMap::from([(
            session.runtime_instance_ref().into(),
            session.clone(),
        )]),
        ..InstanceSourceWork::default()
    });
    let sessions = work
        .lock()
        .unwrap()
        .stop_and_capture_ordinary_task_sessions();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].interruption_proof().is_none());
    assert_eq!(
        work.lock().unwrap().prepare_retirement(),
        Err("component.instance_work_draining")
    );
    process.stop();
    let mut durable_retirements = 0;
    // This is the production drain's snapshot/proof/retire sequence. No Task
    // binding, Task query, report pull, ACK or recovery function is available.
    let sessions = work
        .lock()
        .unwrap()
        .stop_and_capture_ordinary_task_sessions();
    for original in sessions {
        if let Some(proof) = original.interruption_proof() {
            retire_interrupted_task_work(&work, &owner, &original, &proof, || {
                durable_retirements += 1;
                Ok(1)
            })
            .unwrap();
        }
    }
    assert_eq!(durable_retirements, 1);
    let mut work = work.lock().unwrap();
    assert_eq!(work.prepare_retirement(), Ok(()));
    assert!(work.pins.is_empty());
    assert!(work.ordinary_task_sessions.is_empty());
    assert_eq!(work.require_admission(), Err(DENIED));
}

#[test]
fn ordinary_task_parent_pin_keeps_its_original_code_version_when_the_source_head_upgrades() {
    let original = tests::metadata_fixture_source("0.2.0", RuntimeAdmissionState::Active, None);
    let original_version = Arc::clone(original.active_version("user.source_test").unwrap());
    let upgraded = tests::metadata_fixture_source("0.3.0", RuntimeAdmissionState::Active, None);
    let upgraded_version = upgraded.active_version("user.source_test").unwrap();
    let instance = RuntimeVersionPin {
        pin_id: "instance:original".into(),
        component_id: "user.source_test".into(),
        component_version: original_version
            .package()
            .author_manifest()
            .component_version
            .clone(),
        version_digest: original_version.package().version_digest().into(),
        owner: original.owner().clone(),
        kind: RuntimePinKind::Instance,
        parent_pin_id: None,
        host_session_ref: "host:original".into(),
        session_ref: "instance-session:original".into(),
    };
    let task = RuntimeVersionPin {
        pin_id: "task:original".into(),
        kind: RuntimePinKind::Task,
        parent_pin_id: Some(instance.pin_id.clone()),
        session_ref: "workbench:original".into(),
        ..instance.clone()
    };
    assert!(source_pin_parent_matches(
        &task,
        RuntimePinKind::Task,
        &instance,
        RuntimePinKind::Instance
    ));
    let new_head = RuntimeVersionPin {
        component_version: upgraded_version
            .package()
            .author_manifest()
            .component_version
            .clone(),
        version_digest: upgraded_version.package().version_digest().into(),
        ..instance
    };
    assert!(!source_pin_parent_matches(
        &task,
        RuntimePinKind::Task,
        &new_head,
        RuntimePinKind::Instance
    ));
    assert_eq!(
        original_version
            .package()
            .author_manifest()
            .component_version,
        "0.2.0"
    );
    assert_eq!(
        upgraded_version
            .package()
            .author_manifest()
            .component_version,
        "0.3.0"
    );
}
