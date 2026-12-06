use super::*;

#[test]
fn local_realm_accepts_the_main_renderer_but_not_its_browser_child() {
    let app = tauri::test::mock_app();
    let url = tauri::WebviewUrl::App("index.html".into());
    let main = tauri::WebviewWindowBuilder::new(&app, "main", url.clone())
        .build()
        .expect("main renderer");
    let browser = app
        .get_window("main")
        .expect("main native window")
        .add_child(
            tauri::webview::WebviewBuilder::new("browser-child", url),
            tauri::LogicalPosition::new(0, 0),
            tauri::LogicalSize::new(100, 100),
        )
        .expect("attach browser");
    assert!(app.get_webview_window("main").is_none());

    assert_eq!(require_main_renderer(main.as_ref()), Ok(()));
    assert_eq!(
        require_main_renderer(&browser),
        Err("component.local_bundle.local_window_required")
    );
}

#[test]
fn explicit_owner_retirement_removes_only_its_records_and_releases_host_references() {
    let first = Arc::new(("person-a", "workspace-a", "instance-a"));
    let second = Arc::new(("person-a", "workspace-a", "instance-b"));
    let other = Arc::new(("person-b", "workspace-b", "instance-a"));
    let mut records = BTreeMap::from([
        ("a".to_owned(), Arc::clone(&first)),
        ("b".to_owned(), Arc::clone(&second)),
        ("other".to_owned(), Arc::clone(&other)),
    ]);
    let retired = drain_owned_records(&mut records, |record| record.0 == "person-a");
    assert_eq!(retired.len(), 2);
    assert_eq!(records.len(), 1);
    assert!(Arc::ptr_eq(&records["other"], &other));
    assert!(drain_owned_records(&mut records, |record| record.0 == "person-a").is_empty());
    drop(retired);
    assert_eq!(Arc::strong_count(&first), 1);
    assert_eq!(Arc::strong_count(&second), 1);
}

#[test]
fn instance_retirement_does_not_remove_another_owner_or_workspace() {
    let entries = [
        ("a", ("person-a", "workspace-a", "instance-a")),
        ("b", ("person-a", "workspace-b", "instance-a")),
        ("c", ("person-b", "workspace-a", "instance-a")),
        ("d", ("person-a", "workspace-a", "instance-b")),
    ];
    let mut records = entries
        .into_iter()
        .map(|(key, owner)| (key.to_owned(), Arc::new(owner)))
        .collect::<BTreeMap<_, _>>();
    let retired = drain_owned_records(&mut records, |owner| {
        *owner == ("person-a", "workspace-a", "instance-a")
    });
    assert_eq!(retired.len(), 1);
    assert_eq!(
        records.keys().map(String::as_str).collect::<Vec<_>>(),
        ["b", "c", "d"]
    );
}

#[test]
fn surface_candidate_snapshot_does_not_hold_host_map_while_presentation_is_blocked() {
    use std::sync::mpsc;
    use std::time::Duration;

    let presentation = Arc::new(Mutex::new(()));
    let records = Arc::new(Mutex::new(BTreeMap::from([(
        "first".to_owned(),
        Arc::clone(&presentation),
    )])));
    let held_presentation = presentation.lock().unwrap();
    let (ready, ready_rx) = mpsc::channel();
    let reader_records = Arc::clone(&records);
    let reader = std::thread::spawn(move || {
        let candidates = snapshot_owned_records(&reader_records).unwrap();
        ready.send(()).unwrap();
        for candidate in candidates {
            let _state = candidate.lock().unwrap();
        }
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let map_available = records.try_lock().is_ok();
    drop(held_presentation);
    reader.join().unwrap();
    assert!(
        map_available,
        "a blocked presentation must not block native publication"
    );

    let source = include_str!("component_local_realm.rs");
    let surface = source
        .split("fn surface(&self,")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn retire_person(")
        .next()
        .unwrap();
    assert!(surface.contains("snapshot_owned_records(&self.inner.records)?"));
    assert!(!surface.contains("self.inner.records.lock()"));
}
use yichen_contracts::{
    ComponentBackgroundPolicy, ComponentRuntimeRenderer, ComponentTrustLevel,
    ComponentViewBindingState, ComponentViewGeometry, ComponentViewKind,
};

fn attachment() -> Attachment {
    Attachment {
        binding: ComponentViewBinding {
            binding_id: "view-one".into(),
            instance_id: "instance-one".into(),
            component_id: "user.test".into(),
            component_version: "0.0.0".into(),
            title: "Test".into(),
            view_id: "window".into(),
            view_kind: ComponentViewKind::Window,
            trust_level: ComponentTrustLevel::TrustedLocal,
            render_target: ComponentRenderTarget::TrustedLocalBundle {
                bundle_id: "user.test.bundle".into(),
                export_id: "TestRenderer".into(),
            },
            geometry: ComponentViewGeometry {
                min_width: 1,
                min_height: 1,
                default_width: 200,
                default_height: 100,
                max_width: None,
                max_height: None,
                resizable: true,
            },
            desktop_session_id: "desktop-personal".into(),
            logical_desktop_id: "desktop-one".into(),
            viewport_style_id: "default".into(),
            style_profile_ref: "user.test.default".into(),
            background_policy: ComponentBackgroundPolicy::None,
            effect_ids: vec![],
            state: ComponentViewBindingState::Active,
            revision: 1,
        },
        surface_ref: "surface-one".into(),
        session: "session-one".into(),
        renderer_id: "TestRenderer".into(),
        admitted_revision: 1,
        bounds: BrowserSurfaceBounds {
            x: 3,
            y: 4,
            width: 200,
            height: 100,
        },
        regions: vec![],
        visible: false,
        mounted: false,
    }
}

#[test]
fn installed_author_protocol_is_closed_and_cannot_select_native_commands_or_targets() {
    for method in [
        "getStatus",
        "localRealmReady",
        "privateOwnerReportAck",
        "documentSaveCommit",
        "pdfExportBegin",
        "pdfExportChunk",
        "pdfExportCommit",
        "pdfExportRelease",
        "pdfExportResultRead",
        "pdfExportResultRelease",
        "pptxExportBegin",
        "pptxExportChunk",
        "pptxExportCommit",
        "pptxExportRelease",
        "pptxExportResultRead",
        "pptxExportResultRelease",
        "taskImageImport",
        "taskImageRead",
        "taskImageRelease",
        "taskSubmit",
    ] {
        let request =
            AuthorRequest::parse(&json!({"request_id":"r1","method":method,"args":{}}).to_string())
                .expect("finite method");
        assert_eq!(request.sequence(), Some(1));
    }
    for value in [
        json!({"request_id":"r1","method":"invoke","args":{"command":"identity.create"}}),
        json!({"request_id":"r1","method":"pdfExportInvoke","args":{}}),
        json!({"request_id":"r1","method":"pptxExportInvoke","args":{}}),
        json!({"request_id":"r1","method":"taskImageInvoke","args":{}}),
        json!({"request_id":"r1","method":"export-xlsx","args":{}}),
        json!({"request_id":"r1","method":"document_io_export_pdf_pages","args":{}}),
        json!({"request_id":"r1","method":"getStatus","args":{},"instance_id":"another"}),
        json!({"request_id":"r1","method":"getStatus","args":[]}),
        json!({"request_id":"r0","method":"getStatus","args":{}}),
        json!({"request_id":"r01","method":"getStatus","args":{}}),
        json!({"request_id":"r9007199254740992","method":"getStatus","args":{}}),
        json!({"request_id":"r1);code()","method":"getStatus","args":{}}),
    ] {
        assert!(AuthorRequest::parse(&value.to_string()).is_err());
    }
}

#[test]
fn shared_entry_rejects_per_display_code_and_style_before_execution() {
    let renderer = ComponentRuntimeRenderer {
        render_target_id: "window".into(),
        bundle_id: "bundle".into(),
        export_id: "WindowRenderer".into(),
        script_path: "renderers/shared.js".into(),
        style_path: "renderers/shared.css".into(),
    };
    let mut other = renderer.clone();
    other.render_target_id = "summary".into();
    other.export_id = "SummaryRenderer".into();
    assert!(shared_renderer_paths(&[renderer.clone(), other.clone()]).is_ok());
    other.script_path = "renderers/second.js".into();
    assert_eq!(
        shared_renderer_paths(&[renderer.clone(), other.clone()]),
        Err("component.local_bundle.shared_entry_required")
    );
    other.script_path = renderer.script_path.clone();
    other.style_path = "renderers/second.css".into();
    assert!(shared_renderer_paths(&[renderer, other]).is_err());
}

#[test]
fn attachment_mount_ack_requires_original_session_binding_and_admission_revision() {
    let mut set = AttachmentSet {
        revision: 3,
        entries: BTreeMap::from([("surface-one".into(), attachment())]),
    };
    let mut ack = MountedAck {
        surface_ref: "surface-one".into(),
        surface_session_id: "session-one".into(),
        binding_revision: 1,
        attachment_revision: 1,
    };
    set.acknowledge(&ack)
        .expect("a later layout does not invalidate the original React commit");
    assert!(set.entries["surface-one"].mounted);
    ack.surface_session_id = "session-stale".into();
    assert!(set.acknowledge(&ack).is_err());
    ack.surface_session_id = "session-one".into();
    ack.binding_revision = 2;
    assert!(set.acknowledge(&ack).is_err());
    ack.binding_revision = 1;
    ack.attachment_revision = 4;
    assert!(set.acknowledge(&ack).is_err());
    ack.attachment_revision = 0;
    assert!(set.acknowledge(&ack).is_err());
    set.entries.clear();
    ack.attachment_revision = 1;
    assert!(set.acknowledge(&ack).is_err());
}

#[test]
fn attachment_snapshot_has_no_source_bytes_or_private_authority_and_hide_keeps_identity() {
    let mut set = AttachmentSet {
        revision: 1,
        entries: BTreeMap::from([("surface-one".into(), attachment())]),
    };
    let value = set.snapshot();
    let projected = &value["attachments"][0];
    assert_eq!(projected.as_object().unwrap().len(), 8);
    assert_eq!(projected["visible"], false);
    assert_eq!(projected["binding_id"], "view-one");
    for forbidden in [
        "tool_requirements",
        "person_id",
        "version_digest",
        "assets",
        "bootstrap",
    ] {
        assert!(projected.get(forbidden).is_none());
    }
    set.entries.get_mut("surface-one").unwrap().visible = true;
    set.advance().unwrap();
    assert_eq!(set.entries["surface-one"].admitted_revision, 1);
    assert_eq!(set.entries["surface-one"].session, "session-one");
    set.entries.remove("surface-one");
    set.advance().unwrap();
    assert_eq!(set.snapshot()["attachments"], json!([]));
}

#[test]
fn revision_exhaustion_and_unbounded_references_fail_closed() {
    let mut set = AttachmentSet {
        revision: MAX_SAFE_REVISION,
        ..AttachmentSet::default()
    };
    assert!(set.advance().is_err());
    assert_eq!(set.revision, MAX_SAFE_REVISION);
    assert!(valid_reference("local-surface:one+two"));
    for value in ["", "a/b", "a\\b", "a b", "a\n", "<script>"] {
        assert!(!valid_reference(value));
    }
    assert!(!valid_reference(&"a".repeat(193)));
}

fn runtime_projection(feature: &str) -> Arc<LocalRuntimeDescriptor> {
    Arc::new(LocalRuntimeDescriptor {
        source: ComponentInstanceSourceDescriptor {
            canonical_runtime_ref: "captured-runtime".into(),
            data_scope_ref: "captured-data".into(),
            person_id: "owner".into(),
            workspace_id: "workspace".into(),
            component_id: "user.test".into(),
            component_version: "1.0.0".into(),
            version_digest: "a".repeat(64),
            instance_id: "instance".into(),
            source_generation: 7,
        },
        tool_requirements: vec![ComponentToolRequirement {
            package_id: "yichen.component_user_data".into(),
            version_requirement: "^0.1.0".into(),
            requirement: yichen_contracts::ComponentDependencyRequirement::Required,
            feature_slices: vec![feature.into()],
            optional_feature_slices: vec![],
        }],
    })
}

#[test]
fn concurrent_open_preserves_original_runtime_despite_a_new_provider_preflight_failure() {
    let original = runtime_projection("user_data.read");
    for reason in [
        "llm.workbench.state_unavailable",
        "llm.workbench.runtime_unavailable",
        "component.native_provider_unavailable",
    ] {
        let (selected, created) =
            select_prepared_realm(Some(Arc::clone(&original)), Err(reason)).unwrap();
        assert!(!created);
        assert!(Arc::ptr_eq(&selected, &original));
        assert_eq!(
            selected.tool_requirements[0].feature_slices,
            ["user_data.read"]
        );
    }
    let (selected, created) = select_prepared_realm(
        Some(Arc::clone(&original)),
        Ok(runtime_projection("user_data.delete")),
    )
    .unwrap();
    assert!(!created);
    assert!(Arc::ptr_eq(&selected, &original));
    assert_eq!(
        selected.tool_requirements[0].feature_slices,
        ["user_data.read"]
    );
}

#[test]
fn new_realm_selection_requires_preflight_and_racing_publications_reuse_one_original() {
    assert!(matches!(
        select_prepared_realm::<Arc<LocalRuntimeDescriptor>>(
            None,
            Err("llm.workbench.state_unavailable")
        ),
        Err("llm.workbench.state_unavailable")
    ));
    let records = Arc::new(Mutex::new(BTreeMap::new()));
    let prepared = Arc::new(std::sync::Barrier::new(2));
    let handles = ["user_data.read", "user_data.delete"].map(|feature| {
        let records = Arc::clone(&records);
        let prepared = Arc::clone(&prepared);
        std::thread::spawn(move || {
            let candidate = runtime_projection(feature);
            let reference = candidate.source.canonical_runtime_ref.clone();
            prepared.wait();
            let mut records = records.lock().unwrap();
            let (selected, created) =
                select_prepared_realm(records.get(&reference).cloned(), Ok(candidate)).unwrap();
            if created {
                records.insert(reference, Arc::clone(&selected));
            }
            (selected, created)
        })
    });
    let [first, second] = handles.map(|handle| handle.join().unwrap());
    assert_ne!(first.1, second.1);
    assert!(Arc::ptr_eq(&first.0, &second.0));
    let records = records.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert!(Arc::ptr_eq(&records["captured-runtime"], &first.0));
}

#[test]
fn surface_open_wires_native_projection_outside_records_and_identity_publication_locks() {
    let source = include_str!("component_local_realm.rs");
    let open = source
        .split_once("pub(crate) async fn component_local_surface_open(")
        .unwrap()
        .1
        .split_once("#[tauri::command]")
        .unwrap()
        .0;
    assert!(!source.contains("fn granted_tool_requirements("));
    let (lookup, remaining) = open.split_once("let prepared = (|| {").unwrap();
    assert!(lookup.contains("records.get(&descriptor.canonical_runtime_ref).cloned()"));
    assert!(lookup.contains("Some(record) => (record, false)"));
    let (preflight, remaining) = remaining.split_once("})();").unwrap();
    for required in [
        "identity.check_interconnect_scope(&scope)?",
        "source.require_new_admission()?",
        "derive_local_tool_support(",
        "&source.pin().owner",
        ".granted_features()",
        "tool_requirements: support.tool_requirements",
    ] {
        assert!(
            preflight.contains(required),
            "missing preflight wiring: {required}"
        );
    }
    assert!(!preflight.contains("records.lock()"));
    assert!(!preflight.contains("with_current_interconnect_scope"));
    let (publication, attached) = remaining.split_once("})?").unwrap();
    assert!(publication.contains("with_current_interconnect_scope(&scope"));
    assert!(publication.contains("records.lock()"));
    assert!(publication.contains("select_prepared_realm("));
    for forbidden in [
        "derive_local_tool_support(",
        "require_new_admission(",
        ".current(&app)",
        "capture_instance_source(",
        "capture_local_runtime_view(",
    ] {
        assert!(
            !publication.contains(forbidden),
            "query under publication lock: {forbidden}"
        );
    }
    let same_source = attached
        .find("Arc::ptr_eq(&record.source, &source)")
        .unwrap();
    let current = attached.find("record.current(&app)?").unwrap();
    let original_scope = attached
        .find("identity.check_interconnect_scope(&scope)?")
        .unwrap();
    let presentation = attached.find("record.state.lock()").unwrap();
    assert!(same_source < current && current < original_scope && original_scope < presentation);
}

#[test]
fn runtime_rpc_media_availability_is_separate_from_author_source_claims() {
    let runtime = LocalRuntimeDescriptor {
        source: ComponentInstanceSourceDescriptor {
            canonical_runtime_ref: "captured-runtime".into(),
            data_scope_ref: "captured-data".into(),
            person_id: "owner".into(),
            workspace_id: "workspace".into(),
            component_id: "user.test".into(),
            component_version: "1.0.0".into(),
            version_digest: "a".repeat(64),
            instance_id: "instance".into(),
            source_generation: 7,
        },
        tool_requirements: Vec::new(),
    };
    assert!(
        serde_json::to_value(&runtime)
            .unwrap()
            .get("media_protocol_available")
            .is_none()
    );
    for available in [false, true] {
        let value = serde_json::to_value(LocalRuntimeRpcDescriptor {
            runtime: &runtime,
            media_protocol_available: available,
        })
        .unwrap();
        assert_eq!(value["media_protocol_available"], available);
        assert_eq!(value["source"]["canonical_runtime_ref"], "captured-runtime");
        assert!(value["source"].get("media_protocol_available").is_none());
    }
    for request in [
        json!({"request_id":"r1","method":"mediaProtocolAvailable","args":{"available":true}}),
        json!({"request_id":"r1","method":"localRealmReady","args":{},"media_protocol_available":true}),
    ] {
        assert!(AuthorRequest::parse(&request.to_string()).is_err());
    }
}

#[test]
fn profile_upkeep_is_lazy_bounded_blocking_work_outside_publication_locks() {
    let source = include_str!("component_local_realm.rs");
    assert!(source.contains("profiles: Arc<ProfileCache>"));
    assert!(!source.contains(".profiles.join("));
    let constructor = source
        .split_once("pub(crate) fn new(")
        .unwrap()
        .1
        .split_once("fn record(")
        .unwrap()
        .0;
    assert!(constructor.contains("ProfileCache::open(profiles)"));
    assert!(!constructor.contains(".maintain("));
    let upkeep = source
        .split_once("async fn prepare_profile_operation(")
        .unwrap()
        .1
        .split_once("#[tauri::command]")
        .unwrap()
        .0;
    let (ui_observation, blocking) = upkeep.split_once("spawn_blocking(move || {").unwrap();
    assert!(ui_observation.contains("windows::reap_profiles()"));
    assert!(!ui_observation.contains(".maintain("));
    assert!(!ui_observation.contains(".new_profile_path("));
    assert!(blocking.contains("profile.release(exited_at)"));
    assert!(blocking.contains("profiles.maintain(now)"));
    assert!(blocking.contains(".new_profile_path(&port)"));
    for forbidden in [
        "records.lock()",
        "with_current_interconnect_scope",
        "run_on_main_thread",
    ] {
        assert!(!blocking.contains(forbidden));
    }
}

#[test]
fn native_creation_and_scope_retirement_keep_original_profile_responsibility() {
    let windows = include_str!("component_local_realm_windows.rs");
    let creation = windows
        .split_once("pub(super) fn create(")
        .unwrap()
        .1
        .split_once("pub(super) fn present(")
        .unwrap()
        .0;
    let native_created = creation.find("WindowsRealm::create(").unwrap();
    let observation = creation.find(".observe_browser_exit()").unwrap();
    let publication = creation.find("RealmOwner {").unwrap();
    let recheck = creation.find("if record.current(app).is_err()").unwrap();
    let retired = creation.find("retire(reference)").unwrap();
    let success = creation.find("Ok(profile)").unwrap();
    assert!(native_created < observation && observation < publication);
    assert!(publication < recheck && recheck < retired && retired < success);
    assert!(!creation[native_created..].contains("record.current(app)?"));
    assert!(!creation.contains("register_created("));

    let source = include_str!("component_local_realm.rs");
    let open = source
        .split_once("pub(crate) async fn component_local_surface_open(")
        .unwrap()
        .1
        .split_once("#[tauri::command]")
        .unwrap()
        .0;
    assert!(open.find("windows::create(").unwrap() < open.find("receiver.await").unwrap());
    assert!(
        open.find("receiver.await").unwrap() < open.find("created_profile.register()").unwrap()
    );
    assert!(open.contains("spawn_blocking(move || created_profile.register())"));
    assert!(open.contains("(record.surface_state(&current, existing), false)"));
    assert!(!open.contains("return Ok(record.surface_state(&current, existing))"));
    assert!(open.contains("} else if attachment_changed {"));
}

#[test]
fn hiding_is_not_profile_release_and_native_retirement_drops_the_real_owner_first() {
    let source = include_str!("component_local_realm.rs");
    let hide = source
        .split_once("pub(crate) async fn component_local_surface_hide(")
        .unwrap()
        .1
        .split_once("#[tauri::command]")
        .unwrap()
        .0;
    for forbidden in ["retire_record(", "mark_released(", "windows::retire("] {
        assert!(!hide.contains(forbidden));
    }
    let windows = include_str!("component_local_realm_windows.rs");
    let retirement = windows
        .split_once("pub(super) fn retire(")
        .unwrap()
        .1
        .split_once("fn presentation_clip(")
        .unwrap()
        .0;
    assert!(retirement.find("drop(realm)").unwrap() < retirement.find("RetiredProfile {").unwrap());
    assert!(!retirement.contains("mark_released("));
    let release = windows
        .split_once("pub(super) fn release(")
        .unwrap()
        .1
        .split_once("pub(super) fn abandon(")
        .unwrap()
        .0;
    assert!(release.contains(".mark_released(&registration, exited_at)"));
    assert!(release.find(".mark_released(").unwrap() < release.find(".released()").unwrap());
    assert!(!release.contains("unix_time_ms("));

    let ui_refresh = windows
        .split_once("impl RetiredProfile {")
        .unwrap()
        .1
        .split_once("pub(super) fn abandon_profiles(")
        .unwrap()
        .0;
    assert!(!ui_refresh.contains(".abandon()"));
    assert!(!ui_refresh.contains("abandon_unconfirmed("));
    let blocking_abandon = windows
        .split_once("pub(super) fn abandon_profiles(")
        .unwrap()
        .1
        .split_once("pub(super) fn with_realm<T>(")
        .unwrap()
        .0;
    assert!(blocking_abandon.contains("spawn_blocking(move || {"));
    assert!(blocking_abandon.contains("profile.abandon()"));
}
