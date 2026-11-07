use std::cell::RefCell;
use std::fs;

use super::*;

#[derive(Default)]
struct TraceFault {
    fail_next: bool,
    calls: usize,
    failures: usize,
}

thread_local! {
    static TRACE_FAULT: RefCell<Option<TraceFault>> = const { RefCell::new(None) };
}

pub(super) fn before_cleanup_trace() -> Result<(), &'static str> {
    TRACE_FAULT.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(fault) = slot.as_mut() else {
            return Ok(());
        };
        fault.calls += 1;
        if std::mem::take(&mut fault.fail_next) {
            fault.failures += 1;
            return Err("desktop.random_unavailable");
        }
        Ok(())
    })
}

struct OneShotTraceFault;

impl OneShotTraceFault {
    fn install() -> Self {
        TRACE_FAULT.with(|slot| {
            assert!(slot.borrow().is_none(), "no nested trace injection");
            *slot.borrow_mut() = Some(TraceFault {
                fail_next: true,
                ..TraceFault::default()
            });
        });
        Self
    }

    fn assert_counts(&self, expected_calls: usize, expected_failures: usize) {
        TRACE_FAULT.with(|slot| {
            let slot = slot.borrow();
            let fault = slot.as_ref().expect("active trace injection");
            assert_eq!(
                (fault.calls, fault.failures),
                (expected_calls, expected_failures)
            );
        });
    }
}

impl Drop for OneShotTraceFault {
    fn drop(&mut self) {
        TRACE_FAULT.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

#[test]
fn reaper_trace_failure_returns_cancelling_and_retries_real_component_cleanup() {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("owned fixture parent");
    let root = parent.join(format!(
        "yichen-r14-reaper-trace-{}",
        random_hex(8).expect("owned fixture suffix")
    ));
    let layout = yichen_runtime::DataRootLayout::initialize(
        &std::env::current_exe().expect("test executable"),
        Some(&root),
    )
    .expect("new isolated fixture layout");
    let root = root.canonicalize().expect("owned fixture absolute root");
    assert_eq!(root.parent(), Some(parent.as_path()));
    println!("R14 reaper trace synthetic fixture: {}", root.display());
    let file_picker = DesktopFilePickerState::default();
    let registry = file_picker.registry();
    let app = tauri::Builder::<tauri::Wry>::default()
        .any_thread()
        .manage(DesktopModeState::new(&layout).expect("isolated mode state"))
        .manage(DesktopResourceManagerState::new(
            Arc::clone(&registry),
            root.join("managed"),
        ))
        .manage(DesktopComponentState::new().expect("component host"))
        .manage(file_picker)
        .manage(DesktopMediaSourceState::new(registry))
        .build(tauri::test::mock_context::<tauri::Wry, _>(
            tauri::test::noop_assets(),
        ))
        .expect("windowless test AppHandle");
    assert!(
        app.webview_windows().is_empty(),
        "no real UI or renderer is loaded"
    );
    let state = DesktopResourceUseState::new().expect("resource-use owner");
    let now = unix_time_ms().expect("fixture clock");
    let prepared_at = now - RESOURCE_USE_PREPARE_LEASE_MS - 1;
    let target = ResourceUseTarget::Local {
        resource_id: 7401,
        item_id: None,
    };
    let request = ResourceUsePrepareRequest {
        target: target.clone(),
        idempotency_key: "r14-trace-fault".to_owned(),
        instance_policy: ResourceUseInstancePolicy::AlwaysCreate,
        requested_instance_id: None,
    };
    let BeginPrepare::Reserved(use_id) = state
        .begin_prepare("person", "workspace", &request, prepared_at)
        .expect("reserve use")
    else {
        panic!("fresh use must reserve");
    };
    let pipeline = ComponentPipeline {
        pipeline_id: "resource.test.component/v1".to_owned(),
        component_id: "yichen.inspiration_generator".to_owned(),
        tool_id: "example.fixture.content.open".to_owned(),
        capabilities: vec!["open".to_owned()],
    };
    let trace = yichen_contracts::TraceContext::root(
        "0123456789abcdef0123456789abcdef",
        "0123456789abcdef",
    )
    .expect("fixed fixture trace");
    let components = app.state::<DesktopComponentState>();
    let (instance_id, created) = resolve_component_instance(ResolveComponentInstanceInput {
        components: components.inner(),
        person_id: "person",
        workspace_id: "workspace",
        component_id: &pipeline.component_id,
        policy: ResourceUseInstancePolicy::AlwaysCreate,
        requested_instance_id: None,
        reservation_owner: &use_id,
        trace: &trace,
    })
    .expect("real transient component reservation");
    assert!(created);
    let snapshot = prepared_component_snapshot(
        &use_id,
        target,
        &pipeline,
        instance_id.clone(),
        created,
        prepared_at,
    );
    state
        .finish_prepare(
            &use_id,
            snapshot,
            ResourceUseExecutionPlan::Component {
                component_id: pipeline.component_id,
                tool_id: pipeline.tool_id,
                instance_id: instance_id.clone(),
                command: Box::new(ResourceUseComponentCommand::Ready(serde_json::json!({}))),
                network_stream_token: Box::new(None),
                provider_ref: None,
            },
            prepared_at + 1,
        )
        .expect("prepared resource owner");
    let initial_signal = *state
        .reaper_signal
        .0
        .lock()
        .expect("initial reaper generation");
    let fault = OneShotTraceFault::install();

    assert_eq!(
        state.reap_expired(app.handle()),
        Err("resource.use_cleanup_failed")
    );
    fault.assert_counts(1, 1);
    let retry_at = {
        let inner = state.shared.lock().expect("failed reaper owner");
        let pending = inner
            .operations
            .get(&use_id)
            .expect("failed operation retained");
        assert!(
            !pending.cancelling,
            "trace failure must return cancellation ownership"
        );
        assert!(
            pending.plan.is_some(),
            "failed cleanup must retain its concrete plan"
        );
        assert_eq!(pending.snapshot.phase, ResourceUsePhase::Cancelled);
        assert_eq!(
            pending.snapshot.error_code.as_deref(),
            Some("desktop.random_unavailable")
        );
        assert!(
            pending.cleanup_retry_at_unix_ms
                >= pending.snapshot.updated_at_unix_ms + RESOURCE_USE_CLEANUP_RETRY_MS
        );
        assert!(
            inner.active_targets.values().any(|id| id == &use_id),
            "target remains owned until cleanup succeeds"
        );
        pending.cleanup_retry_at_unix_ms
    };
    assert!(
        components
            .is_transient_instance(&instance_id)
            .expect("retained component reservation")
    );
    assert_eq!(
        *state
            .reaper_signal
            .0
            .lock()
            .expect("failure wake generation"),
        initial_signal + 1
    );
    assert!(
        state
            .claim_expired(retry_at - 1)
            .expect("pre-deadline claim")
            .is_empty()
    );
    state
        .wait_for_reaper_deadline()
        .expect("original retry deadline wakes the reaper");

    assert_eq!(state.reap_expired(app.handle()), Ok(1));
    fault.assert_counts(2, 1);
    {
        let inner = state.shared.lock().expect("completed reaper owner");
        let completed = inner
            .operations
            .get(&use_id)
            .expect("cancelled receipt retained");
        assert!(!completed.cancelling);
        assert!(
            completed.plan.is_none(),
            "successful real cleanup alone releases the plan"
        );
        assert!(!inner.active_targets.values().any(|id| id == &use_id));
    }
    assert_eq!(
        components.is_transient_instance(&instance_id),
        Err("component.instance_unavailable"),
        "successful real cleanup destroys the reserved instance"
    );
    println!(
        "R14 real reaper: reap_calls=2 trace_calls=2 injected_trace_failures=1 explicit_deadline_retries=1 transient_reservations_created=1 destroyed=1 product_app_main=0 windows=0 sql=0 model=0"
    );

    drop(fault);
    drop(components);
    drop(app);
    fs::remove_dir_all(&root).expect("remove only owned synthetic fixture root");
}
