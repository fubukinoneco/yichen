use super::*;
use yichen_contracts::{CommandOutcome, TraceContext};

type Retirements = Arc<Mutex<Vec<ComponentInstanceRecord>>>;

fn trace() -> TraceContext {
    TraceContext::root("1".repeat(32), "2".repeat(16)).expect("trace")
}

fn observing_host(failure: Option<&'static str>) -> (Arc<DesktopComponentState>, Retirements) {
    let host = Arc::new(DesktopComponentState::new().expect("host"));
    let weak = Arc::downgrade(&host);
    let records = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&records);
    host.bind_instance_retirement_sink(Arc::new(move |instance| {
        let host = weak.upgrade().expect("original host");
        let _operation = host
            .component_operation
            .try_write()
            .expect("operation released");
        let _metadata = host
            .metadata_operation
            .try_lock()
            .expect("metadata released");
        assert_eq!(instance.state, ComponentInstanceState::Destroyed);
        // Committed transient reservations leave the manager immediately. The
        // original runtime still proves destruction for both instance kinds.
        let runtime = host
            .runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: instance.instance_id.clone(),
                person_id: instance.person_id.clone(),
                workspace_id: instance.workspace_id.clone(),
            })
            .expect("committed runtime");
        assert_eq!(
            runtime.instance.lifecycle,
            yichen_contracts::InstanceLifecycle::Destroyed
        );
        captured.lock().unwrap().push(instance.clone());
        failure.map_or(Ok(()), Err)
    }))
    .expect("bind once");
    (host, records)
}

fn control(
    host: &DesktopComponentState,
    instance: &ComponentInstanceRecord,
    action: ComponentInstanceControlAction,
) -> Result<ComponentInstanceRecord, &'static str> {
    let response = host.handle_instance_control(
        CommandEnvelope::new(
            trace(),
            "retirement-control",
            COMPONENT_INSTANCE_CONTROL_COMMAND,
            ComponentInstanceControlRequest {
                instance_id: instance.instance_id.clone(),
                expected_revision: instance.revision,
                action,
            },
        )
        .unwrap(),
        Some((instance.person_id.clone(), instance.workspace_id.clone())),
    )?;
    let CommandOutcome::Succeeded { data } = response.outcome else {
        panic!("successful control response")
    };
    Ok(data.instance)
}

fn reserved(host: &DesktopComponentState) -> ComponentInstanceRecord {
    let response = host
        .handle_transient_create(
            CommandEnvelope::new(
                trace(),
                "resource-retirement-create",
                COMPONENT_INSTANCE_CREATE_COMMAND,
                ComponentInstanceCreateRequest {
                    catalog: host.catalog_snapshot().unwrap().catalog,
                    component_id: "yichen.inspiration_generator".to_owned(),
                },
            )
            .unwrap(),
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
            "original-reservation",
        )
        .unwrap();
    let CommandOutcome::Succeeded { data } = response.outcome else {
        panic!("reserved instance")
    };
    data.instance.unwrap()
}

fn release_reserved(
    host: &DesktopComponentState,
    instance: &ComponentInstanceRecord,
) -> Result<bool, &'static str> {
    host.destroy_resource_reservation(
        &instance.person_id,
        &instance.workspace_id,
        &instance.instance_id,
        "original-reservation",
    )
}

#[test]
fn committed_control_notifies_after_locks_but_suspend_and_resume_do_not() {
    let (host, events) = observing_host(None);
    let active = super::tests::create_instance(&host, "yichen.inspiration_generator");
    let suspended = control(&host, &active, ComponentInstanceControlAction::Suspend).unwrap();
    let resumed = control(&host, &suspended, ComponentInstanceControlAction::Resume).unwrap();
    assert!(events.lock().unwrap().is_empty());
    let destroyed = control(&host, &resumed, ComponentInstanceControlAction::Destroy).unwrap();
    assert_eq!(events.lock().unwrap().as_slice(), &[destroyed]);
}

#[test]
fn rejected_or_rolled_back_control_never_retires_the_native_instance() {
    let (host, events) = observing_host(None);
    let active = super::tests::create_instance(&host, "yichen.inspiration_generator");
    let mut stale = active.clone();
    stale.revision += 1;
    assert_eq!(
        control(&host, &stale, ComponentInstanceControlAction::Destroy),
        Err("component.instance_control_revision_conflict")
    );
    let mut other_owner = active.clone();
    other_owner.person_id = "person-02".to_owned();
    assert_eq!(
        control(&host, &other_owner, ComponentInstanceControlAction::Destroy),
        Err("component.instance_context_mismatch")
    );
    host.commands.fail_next_clear_for_test();
    assert_eq!(
        control(&host, &active, ComponentInstanceControlAction::Destroy),
        Err("component.instance_destroy_cleanup_failed")
    );
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(host.instances.get(&active.instance_id).unwrap(), active);
    control(&host, &active, ComponentInstanceControlAction::Destroy).unwrap();
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn reservation_compensation_only_retires_the_original_committed_instance() {
    let (host, events) = observing_host(None);
    let active = reserved(&host);
    assert_eq!(
        host.destroy_resource_reservation(
            &active.person_id,
            &active.workspace_id,
            &active.instance_id,
            "other-reservation"
        ),
        Ok(false)
    );
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(release_reserved(&host, &active), Ok(true));
    assert_eq!(release_reserved(&host, &active), Ok(false));
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].instance_id, active.instance_id);
    assert_eq!(events[0].person_id, active.person_id);
    assert_eq!(events[0].workspace_id, active.workspace_id);
}

#[test]
fn reservation_rollback_keeps_the_page_until_destruction_commits() {
    let (host, events) = observing_host(None);
    let active = reserved(&host);
    host.commands.fail_next_clear_for_test();
    assert_eq!(
        release_reserved(&host, &active),
        Err("component.instance_destroy_cleanup_failed")
    );
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(host.instances.get(&active.instance_id).unwrap(), active);
    assert_eq!(release_reserved(&host, &active), Ok(true));
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn drain_preserves_prior_retirements_when_a_later_instance_fails() {
    let (host, events) = observing_host(None);
    let first = super::tests::create_instance(&host, "yichen.inspiration_generator");
    assert_eq!(
        host.drain_runtime_instances(
            &first.person_id,
            &first.workspace_id,
            &first.component_id,
            vec![first.instance_id.clone(), "missing-instance".to_owned()]
        ),
        Err("component.instance_unavailable")
    );
    assert_eq!(events.lock().unwrap().len(), 1);
    let (retired, waiting) = host
        .drain_runtime_instances(
            &first.person_id,
            &first.workspace_id,
            &first.component_id,
            vec![first.instance_id.clone()],
        )
        .unwrap();
    assert_eq!(retired, vec![first.instance_id]);
    assert_eq!(waiting, 0);
    assert_eq!(events.lock().unwrap().len(), 2);
}

#[test]
fn source_settlement_error_does_not_skip_committed_native_retirement() {
    let (host, events) = observing_host(None);
    let active = super::tests::create_instance(&host, "yichen.inspiration_generator");
    let destroyed = control(&host, &active, ComponentInstanceControlAction::Destroy).unwrap();
    events.lock().unwrap().clear();
    assert_eq!(
        host.complete_instance_retirement(&destroyed, Err("component.source_settlement_failed")),
        Err("component.source_settlement_failed")
    );
    assert_eq!(events.lock().unwrap().as_slice(), &[destroyed]);
}

#[test]
fn native_retirement_error_is_reported_without_rolling_back_destroyed_state() {
    let (host, events) = observing_host(Some("component.native_retirement_failed"));
    let active = super::tests::create_instance(&host, "yichen.inspiration_generator");
    assert_eq!(
        control(&host, &active, ComponentInstanceControlAction::Destroy),
        Err("component.native_retirement_failed")
    );
    assert_eq!(
        host.instances.get(&active.instance_id).unwrap().state,
        ComponentInstanceState::Destroyed
    );
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn native_retirement_sink_cannot_be_replaced() {
    let (host, events) = observing_host(None);
    assert_eq!(
        host.bind_instance_retirement_sink(Arc::new(|_| panic!("replacement must not run"))),
        Err("component.instance_retirement_sink_already_bound")
    );
    let active = super::tests::create_instance(&host, "yichen.inspiration_generator");
    control(&host, &active, ComponentInstanceControlAction::Destroy).unwrap();
    assert_eq!(events.lock().unwrap().len(), 1);
}
