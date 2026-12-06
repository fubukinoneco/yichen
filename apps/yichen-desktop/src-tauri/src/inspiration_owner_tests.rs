use super::*;
use serde_json::json;
#[cfg(windows)]
use yichen_contracts::ComponentInstanceState;

struct Fixture {
    directory: std::path::PathBuf,
    store: ComponentInstanceMetadataStore,
    instance: ComponentInstanceRecord,
}

impl Fixture {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("yichen-inspiration-owner-{}", random_hex(12).unwrap()));
        fs::create_dir(&directory).unwrap();
        let store = ComponentInstanceMetadataStore::new(directory.clone()).unwrap();
        let instance = serde_json::from_value(json!({
            "contract_version": yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
            "instance_id": format!("instance-{}", "b".repeat(32)), "component_id": COMPONENT_ID,
            "component_version": "0.1.9", "person_id": "a".repeat(64), "workspace_id":"workspace-01",
            "desktop_session_id":"desktop-personal", "state":"active", "instance_label": null,
            "created_at_unix_ms":1, "revision":1,
        })).unwrap();
        Self { directory, store, instance }
    }

    #[cfg(windows)]
    fn for_scope(scope: &AuthenticatedInterconnectScope) -> Self {
        let mut fixture = Self::new();
        fixture.instance.instance_id = format!("instance-{}", random_hex(16).unwrap());
        fixture.instance.person_id = scope.native.owner_person_id.clone();
        fixture.instance.workspace_id = scope.native.personal_workspace_id.clone();
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.directory); }
}

fn draft(value: &str) -> Value {
    json!({"draft":template(value), "extra_prompt":{"parts":[]}, "rounds_input":1, "template_library":[], "selected_template_id":"template"})
}

fn snapshot(value: &str) -> Value {
    json!({"template":template(value), "extra_prompt":{"parts":[]}, "rounds_input":1, "session":null,
        "active_execution_ref":null, "delivery_timing":null,"reattach_required_asset_ids":[]})
}

fn template(name: &str) -> Value {
    json!({"schema_version":"1", "template_id":"template", "template_revision":1,
        "name":name, "task_instruction":"", "combination_pattern":"", "row_axis":{"entries":[]}, "fields":[]})
}

#[cfg(windows)]
#[test]
fn inspiration_owner_reloads_single_executor_and_settles_original_task_after_projection_close_and_upgrade() {
    let authenticated = crate::component_user_data::loan::tests::NativeFixture::new();
    let scope = &authenticated.scope;
    let worker = crate::llm_workbench::NativeSessionFixture::start(scope);
    let original = CurrentTaskOrigin::new(scope, worker.session()).unwrap();
    let f = Fixture::for_scope(scope);
    let owner = DesktopInspirationOwner::default();
    let (store, instance) = (&f.store, &f.instance);
    let first = owner.claim(store, instance, 0).unwrap();
    assert_eq!(owner.claim(store, instance, 0).err(), Some("inspiration.execution_already_owned"));
    let draft_written = owner.mutate(store, instance, &first.claim, DocumentMutation::Draft {
        expected_draft_revision:0, draft: draft("first"),
    }, None, None, scope, || Ok(())).unwrap();
    assert_eq!(draft_written.draft_revision, 1);
    assert_eq!(owner.mutate(store, instance, &first.claim, DocumentMutation::Draft {
        expected_draft_revision:0, draft: draft("old view"),
    }, None, None, scope, || Ok(())).err(), Some(CONFLICT));
    owner.mutate(store, instance, &first.claim, DocumentMutation::Begin {
        expected_draft_revision:1, expected_result_revision:0, caller_key:"original-key".into(), result:snapshot("pending"),
    }, Some(1), None, scope, || Ok(())).unwrap();
    assert_eq!(owner.start_submit(store, instance, &first.claim, "original-key", Some("original-key"), 2, None, &original, || Ok(())), Err(DENIED));
    owner.start_submit(store, instance, &first.claim, "original-key", Some("original-key"), 1, None, &original, || Ok(())).unwrap();
    assert_eq!(owner.start_submit(store, instance, &first.claim, "original-key", Some("original-key"), 1, None, &original, || Ok(())), Err(DENIED));
    let execution = format!("task:{}", "d".repeat(64));
    let report = format!("terminal-report:{}", "e".repeat(64));
    owner.renderer_started();
    assert!(owner.claim(store, instance, 0).is_err());
    let mut upgraded = instance.clone();
    upgraded.component_version = "0.2.0".into();
    upgraded.state = ComponentInstanceState::Suspended;
    let second = owner.claim(store, &upgraded, 1).unwrap();
    assert_eq!(second.document.draft, Some(draft("first")));
    assert_eq!(second.document.result, Some(snapshot("pending")));
    assert_eq!(second.document.component_version, "0.1.9");
    assert!(owner.start_submit(store, &upgraded, &first.claim, "original-key", Some("original-key"), 1, None, &original, || Ok(())).is_err());
    let unresolved = owner.observe_admission(store, &upgraded, "original-key", None, false, &original, || Ok(())).unwrap();
    let visible = unresolved.renderer_view();
    assert_eq!(visible["pending"]["caller_key"], "original-key");
    assert!(visible.get("person_id").is_none() && visible["pending"].get("activation_generation").is_none()
        && visible["pending"].get("origin").is_none());
    assert!(unresolved.pending.unwrap().started);
    let same_worker = CurrentTaskOrigin::new(scope, worker.session()).unwrap();
    let admitted = owner.observe_admission(store, &upgraded, "original-key", Some(&execution), false, &same_worker, || Ok(())).unwrap();
    let held = owner.recover(store, &upgraded, &second.claim, || Ok(same_worker.clone()), || -> Result<(), _> {
        panic!("same generation must not mutate")
    }).unwrap();
    assert_eq!(held.revision, admitted.revision);
    assert_eq!(held.require_execution("other-task", &same_worker), Err(DENIED));
    owner.observe_report(store, &upgraded, &execution, &report, &same_worker).unwrap();
    let ack_key = format!("ack:{}", "e".repeat(64));
    assert_eq!(owner.require_ack(store, &upgraded, &report, &ack_key, "accepted", None, &same_worker), Err("inspiration.report_commit_required"));
    let committed = owner.mutate(store, &upgraded, &second.claim, DocumentMutation::Consume {
        expected_result_revision: 1, execution_ref: execution, report_ref: report.clone(),
        disposition: ReportDisposition::Accepted, reason: None, result: snapshot("committed"),
    }, None, None, scope, || Ok(())).unwrap();
    assert!(committed.pending.is_none());
    owner.release(&upgraded, &second.claim).unwrap();
    let recovered_owner = DesktopInspirationOwner::default();
    recovered_owner.require_ack(store, &upgraded, &report, &ack_key, "accepted", None, &same_worker).unwrap();
    recovered_owner.confirm_ack(store, &upgraded, &report, &same_worker, || Ok(())).unwrap();
    let recovered = recovered_owner.read(store, &upgraded).unwrap();
    assert_eq!(recovered.result, Some(snapshot("committed")));
    assert!(recovered.last_ack.unwrap().confirmed);
}

#[cfg(windows)]
#[test]
fn inspiration_owner_requires_native_replacement_and_never_reopens_pending_or_committed_ack() {
    let authenticated = crate::component_user_data::loan::tests::NativeFixture::new();
    let scope = &authenticated.scope;
    let mut worker = crate::llm_workbench::NativeSessionFixture::start(scope);
    let original = CurrentTaskOrigin::new(scope, worker.session()).unwrap();
    let pending = Fixture::for_scope(scope);
    let accepted = Fixture::for_scope(scope);
    let owner = DesktopInspirationOwner::default();
    let execution = format!("task:{}", "d".repeat(64));
    let report = format!("terminal-report:{}", "e".repeat(64));
    let ack_key = format!("ack:{}", "e".repeat(64));
    let prepare = |f: &Fixture| {
        let claim = owner.claim(&f.store, &f.instance, 0).unwrap().claim;
        owner.mutate(&f.store, &f.instance, &claim, DocumentMutation::Begin {
            expected_draft_revision: 0, expected_result_revision: 0, caller_key: "original-key".into(), result: snapshot("pending"),
        }, Some(1), None, scope, || Ok(())).unwrap();
        owner.start_submit(&f.store, &f.instance, &claim, "original-key", Some("original-key"), 1, None, &original, || Ok(())).unwrap();
        claim
    };
    let pending_claim = prepare(&pending);
    let accepted_claim = prepare(&accepted);
    owner.observe_admission(&accepted.store, &accepted.instance, "original-key", Some(&execution), false, &original, || Ok(())).unwrap();
    owner.observe_report(&accepted.store, &accepted.instance, &execution, &report, &original).unwrap();
    owner.mutate(&accepted.store, &accepted.instance, &accepted_claim, DocumentMutation::Consume {
        expected_result_revision: 1, execution_ref: execution.clone(), report_ref: report.clone(),
        disposition: ReportDisposition::Accepted, reason: None, result: snapshot("committed business result"),
    }, None, None, scope, || Ok(())).unwrap();
    let pending_revision = owner.read(&pending.store, &pending.instance).unwrap().revision;
    assert_eq!(owner.recover(&pending.store, &pending.instance, &pending_claim,
        || Err("llm.workbench.runtime_unavailable"), || Ok(())).err(), Some("llm.workbench.runtime_unavailable"));
    assert_eq!(owner.read(&pending.store, &pending.instance).unwrap().revision, pending_revision);
    owner.observe_admission(&pending.store, &pending.instance, "original-key", Some(&execution), false, &original, || Ok(())).unwrap();
    let mut different_scope = scope.clone();
    different_scope.epoch.push('x');
    assert_eq!(CurrentTaskOrigin::new(&different_scope, worker.session()).err(), Some("llm.workbench.identity_changed"));
    worker.restart();
    let replacement = CurrentTaskOrigin::new(scope, worker.session()).unwrap();
    assert_ne!(replacement.binding.worker, original.binding.worker);
    assert_eq!(owner.observe_admission(&pending.store, &pending.instance, "original-key", Some(&execution), false, &replacement, || Ok(())).err(), Some(INTERRUPTED));
    assert_eq!(owner.read(&pending.store, &pending.instance).unwrap().require_execution(&execution, &replacement), Err(INTERRUPTED));
    assert_eq!(owner.observe_report(&pending.store, &pending.instance, &execution, &report, &replacement), Err(INTERRUPTED));
    assert_eq!(owner.require_ack(&accepted.store, &accepted.instance, &report, &ack_key, "accepted", None, &replacement), Err(INTERRUPTED));
    assert_eq!(owner.confirm_ack(&accepted.store, &accepted.instance, &report, &replacement, || Ok(())), Err(INTERRUPTED));
    let retired = owner.recover(&pending.store, &pending.instance, &pending_claim, || Ok(replacement.clone()), || Ok(())).unwrap();
    assert!(retired.pending.is_none());
    assert_eq!(retired.result_revision, 1);
    assert_eq!(retired.renderer_view()["last_unconfirmed"]["reason"], "worker_replaced");
    assert_eq!(retired.renderer_view()["last_unconfirmed"]["caller_key"], "original-key");
    assert_eq!(owner.mutate(&pending.store, &pending.instance, &pending_claim, DocumentMutation::Begin {
        expected_draft_revision: 0, expected_result_revision: 1, caller_key: "original-key".into(), result: snapshot("replay"),
    }, Some(1), None, scope, || Ok(())).err(), Some(DENIED));
    assert!(owner.mutate(&pending.store, &pending.instance, &pending_claim, DocumentMutation::Begin {
        expected_draft_revision: 0, expected_result_revision: 1, caller_key: "fresh-key".into(), result: snapshot("fresh task"),
    }, Some(1), None, scope, || Ok(())).is_ok());
    let history = owner.recover(&accepted.store, &accepted.instance, &accepted_claim, || Ok(replacement), || Ok(())).unwrap();
    assert!(history.last_ack.is_none());
    assert_eq!(history.result, Some(snapshot("committed business result")));
    assert_eq!(history.renderer_view()["last_unconfirmed"]["report_ref"], report);
    assert_eq!(history.renderer_view()["last_unconfirmed"]["execution_ref"], execution);
}

#[cfg(windows)]
#[test]
fn inspiration_owner_reads_schema_one_without_origins_and_keeps_legacy_business_without_acking() {
    let authenticated = crate::component_user_data::loan::tests::NativeFixture::new();
    let scope = &authenticated.scope;
    let worker = crate::llm_workbench::NativeSessionFixture::start(scope);
    let current = CurrentTaskOrigin::new(scope, worker.session()).unwrap();
    let f = Fixture::for_scope(scope);
    let owner = DesktopInspirationOwner::default();
    let claim = owner.claim(&f.store, &f.instance, 0).unwrap().claim;
    let mut legacy = InspirationSessionDocument::empty(&f.instance);
    let report = format!("terminal-report:{}", "e".repeat(64));
    let ack_key = format!("ack:{}", "e".repeat(64));
    legacy.revision = 2;
    legacy.result_revision = 1;
    legacy.result = Some(snapshot("legacy stored content"));
    legacy.last_ack = Some(ReportAck { report_ref: report.clone(), caller_key: ack_key.clone(),
        execution_ref: format!("task:{}", "d".repeat(64)), disposition: ReportDisposition::Accepted,
        reason: None, confirmed: false, origin: None });
    let old_wire = serde_json::to_value(&legacy).unwrap();
    assert_eq!(old_wire["schema_version"], 1);
    assert!(old_wire["last_ack"].get("origin").is_none() && old_wire.get("last_unconfirmed").is_none());
    write_document(&f.store, &f.instance, &legacy, || Ok(())).unwrap();
    let reopened = owner.read(&f.store, &f.instance).unwrap();
    assert_eq!(reopened.renderer_view()["last_ack"]["confirmed"], false);
    assert_eq!(owner.require_ack(&f.store, &f.instance, &report, &ack_key, "accepted", None, &current), Err(ORIGIN_UNVERIFIED));
    let history = owner.recover(&f.store, &f.instance, &claim, || Ok(current), || Ok(())).unwrap();
    assert_eq!(history.result, legacy.result);
    assert_eq!(history.result_revision, legacy.result_revision);
    assert!(history.last_ack.is_none());
    assert_eq!(history.renderer_view()["last_unconfirmed"]["reason"], "origin_unverified");
}

#[test]
fn inspiration_owner_does_not_replace_unsupported_or_corrupt_existing_session() {
    let authenticated = crate::component_user_data::loan::tests::NativeFixture::new();
    let f = Fixture::new();
    let owner = DesktopInspirationOwner::default();
    let claim = owner.claim(&f.store, &f.instance, 0).unwrap().claim;
    let directory = f.store.inspiration_session_directory(&f.instance.person_id, true).unwrap().unwrap();
    let path = directory.join(format!("{}.json", f.instance.instance_id));
    for value in [br#"{"schema_version":99}"#.as_slice(), b"not json".as_slice()] {
        fs::write(&path, value).unwrap();
        assert_eq!(owner.read(&f.store, &f.instance).err(), Some(INVALID));
        assert_eq!(owner.mutate(&f.store, &f.instance, &claim, DocumentMutation::Draft {
            expected_draft_revision:0, draft: draft("replacement"),
        }, None, None, &authenticated.scope, || Ok(())).err(), Some(INVALID));
        assert_eq!(fs::read(&path).unwrap(), value);
    }
}

#[test]
fn inspiration_owner_validates_only_an_exact_task_notice_shape() {
    let id = "b".repeat(64);
    let digest = "a".repeat(64);
    let mut notice: TaskPluginObservation = serde_json::from_value(json!({
        "link":{"plugin_id":"fixture.plugin", "package_digest": digest}, "effect_id":id,
        "phase":"after_turn", "outcome":"completed", "notices":[{"plugin_id":"fixture.plugin",
            "package_digest":digest, "plugin_version":"1.0.0", "hook_id":"task_observation", "label":"Original Task complete"}],
    })).unwrap();
    assert!(notice.valid());
    notice.phase = "after_tool".into();
    assert!(!notice.valid());
    notice.outcome = "succeeded".into();
    assert!(notice.valid());
    notice.notices[0].label = "<script>".into();
    assert!(!notice.valid());
}
