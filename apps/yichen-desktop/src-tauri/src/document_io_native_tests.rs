use super::*;
use serde_json::json;
use yichen_contracts::{
    CommandOutcome, ComponentDependencyRequirement, ComponentInstanceCreateRequest,
    ComponentToolRequirement,
};
use yichen_standard_tools::{DOCUMENT_IO_PACKAGE_ID, DOCUMENT_IO_VERSION};

fn create_component(components: &DesktopComponentState, component_id: &str) -> String {
    let catalog = components.catalog_snapshot().expect("component catalog");
    let response = components
        .handle_create(
            CommandEnvelope::new(
                ipc::fresh_trace().expect("trace"),
                format!("pdf-create-{component_id}"),
                crate::component_host::COMPONENT_INSTANCE_CREATE_COMMAND,
                ComponentInstanceCreateRequest {
                    catalog: catalog.catalog,
                    component_id: component_id.to_owned(),
                },
            )
            .expect("create request"),
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
        )
        .expect("create component");
    let CommandOutcome::Succeeded { data } = response.outcome else {
        panic!("component creation failed");
    };
    data.instance.expect("ready component").instance_id
}

#[test]
fn export_scope_uses_real_component_ownership_and_declared_feature_authority() {
    const EXPORTER: &str = "yichen.inspiration_generator";
    const IMPORTER: &str = "yichen.research_reader";
    let mut manifests = yichen_components::embedded_author_manifests().expect("author manifests");
    // Keep the real instance and authorization paths, with grants scoped to this test catalog.
    for (component_id, feature) in [(EXPORTER, "document.export"), (IMPORTER, "document.import")] {
        let author = manifests
            .iter_mut()
            .find(|author| author.component_id == component_id)
            .expect("current component fixture");
        author.content.tool_requirements.push(ComponentToolRequirement {
            package_id: DOCUMENT_IO_PACKAGE_ID.to_owned(),
            version_requirement: format!("={DOCUMENT_IO_VERSION}"),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![feature.to_owned()],
            optional_feature_slices: vec![],
        });
    }
    let components =
        DesktopComponentState::with_test_local_catalog(manifests).expect("component host fixture");
    let scope = DocumentPdfComponentScope {
        component_id: EXPORTER.to_owned(),
        instance_id: create_component(&components, EXPORTER),
    };
    assert_eq!(
        authorize_component_export(&components, Some(&scope), "person-01"),
        Ok(())
    );
    assert_eq!(
        authorize_component_export(&components, Some(&scope), "person-02"),
        Err("component.standard_tool_scope_denied")
    );
    let forged = DocumentPdfComponentScope {
        component_id: IMPORTER.to_owned(),
        instance_id: scope.instance_id.clone(),
    };
    assert!(authorize_component_export(&components, Some(&forged), "person-01").is_err());
    let import_only = DocumentPdfComponentScope {
        component_id: IMPORTER.to_owned(),
        instance_id: create_component(&components, IMPORTER),
    };
    for (package, feature) in [
        ("yichen.document_reader", "reader.open"),
        (DOCUMENT_IO_PACKAGE_ID, "document.import"),
    ] {
        assert_eq!(
            components.with_authorized_standard_tool_scope(
                &import_only.component_id,
                &import_only.instance_id,
                "person-01",
                package,
                &[feature],
                || Ok(()),
            ),
            Ok(())
        );
    }
    assert_eq!(
        authorize_component_export(&components, Some(&import_only), "person-01"),
        Err("component.standard_tool_scope_denied")
    );
    assert_eq!(
        authorize_component_export(&components, None, "person-01"),
        Ok(())
    );
}

#[test]
fn pdf_bridge_accepts_no_paths_save_target_or_unknown_scope_fields() {
    let request = json!({"contract_version":1,"pages":[]});
    assert!(serde_json::from_value::<DocumentPdfPagesRequest>(request.clone()).is_ok());
    for field in ["input_path", "output_path", "save_target", "instance_id"] {
        let mut unknown = request.clone();
        unknown[field] = json!("C:/untrusted");
        assert!(serde_json::from_value::<DocumentPdfPagesRequest>(unknown).is_err());
    }
    let mut unknown_scope = request;
    unknown_scope["component_scope"] = json!({"component_id":"yichen.reader","instance_id":"instance-1","permissions":["document.export"]});
    assert!(serde_json::from_value::<DocumentPdfPagesRequest>(unknown_scope).is_err());
}

#[test]
fn export_lease_rejects_overlap_and_releases_on_failure() {
    let state = DesktopDocumentIoNativeState::new(
        PathBuf::from("unused-runtime"),
        PathBuf::from("unused-ocr"),
    );
    let first = state.try_begin_export().expect("first export");
    assert!(matches!(state.try_begin_export(), Err("document_io.busy")));
    drop(first);
    assert!(state.try_begin_export().is_ok());
}

#[test]
fn pdf_bridge_requires_the_local_main_renderer_with_a_browser_child() {
    let app = tauri::test::mock_app();
    let (main, child) = crate::ipc_caller::mock_main_with_child(&app);
    assert_eq!(require_surface(main.as_ref()), Ok(()));
    assert_eq!(
        require_surface(&child),
        Err("document_io.local_owner_surface_required")
    );
    main.navigate("https://outside.invalid/".parse().expect("external URL"))
        .expect("navigate mock renderer");
    assert_eq!(
        require_surface(main.as_ref()),
        Err("document_io.local_owner_surface_required")
    );
}

#[test]
fn bridge_checks_surface_session_epoch_and_component_scope_before_return() {
    let source = include_str!("document_io_native.rs");
    assert!(source.contains("standard_tasks::require_local_owner_webview(caller,"));
    assert!(source.contains(".authenticated_interconnect_scope()?"));
    assert!(source.contains(".check_interconnect_scope(admitted)"));
    assert!(source.contains("\"yichen.document_io\""));
    assert!(source.contains("&[\"document.export\"]"));
    assert!(source.contains(".export_pdf_pages_controlled("));
    assert!(!source.contains("save_file("));
    assert!(!source.contains("DesktopResourceManagerState"));
}
