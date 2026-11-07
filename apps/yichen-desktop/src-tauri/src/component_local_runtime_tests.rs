use super::*;

#[test]
fn local_runtime_assembly_uses_original_owners_without_a_second_catalog_or_ai_entry() {
    let source = include_str!("component_local_runtime.rs");
    assert!(source.contains("DesktopComponentPackageInstallState::new(&writer)"));
    assert!(source.contains("DesktopComponentLocalRealmState::new(&writer, profiles)"));
    assert!(source.contains(".mod_store_for_workspace(scope.profile.workspace_database_key())?"));
    assert!(!source.contains(".mod_store()?"));
    assert!(source.contains("app.state::<DesktopComponentState>().bind_runtime_source("));
    assert!(!source.contains("DesktopComponentSourceState::"));
    assert!(!source.contains("activate_workspace("));
    assert!(!source.contains("activate_confirmed("));
    assert!(!source.contains("remove_dir_all("));
    assert!(!source.contains("with_current_interconnect_scope("));
}

#[test]
fn local_runtime_profile_namespace_stays_under_original_module_staging() {
    assert_eq!(
        DataDirectory::ModuleStaging.relative_path(),
        "module-staging"
    );
    let source = include_str!("component_local_runtime.rs");
    assert!(source.contains("DataDirectory::ModuleStaging"));
    assert!(source.contains("\"component-realms\""));
    assert!(!source.contains("authenticated_browser_profile_directory"));
    assert!(!source.contains("std::env::temp_dir"));
}

#[test]
fn source_publication_checks_identity_inside_the_component_operation_boundary() {
    let source = include_str!("component_host.rs");
    let body = source
        .split("pub(crate) fn bind_runtime_source(")
        .nth(1)
        .unwrap()
        .split("fn source_snapshot_for_scope(")
        .next()
        .unwrap();
    let lock = body.find(".component_operation").unwrap();
    let identity = body
        .find("identity.check_interconnect_scope(scope)?")
        .unwrap();
    let owner = body
        .find("owner.person_id != scope.native.owner_person_id")
        .unwrap();
    let publication = body
        .find(".bind_workspace(owner, store, host_session_ref, gate)")
        .unwrap();
    assert!(lock < identity && identity < owner && owner < publication);
    assert!(!body.contains("with_current_interconnect_scope"));
}

#[test]
fn startup_binding_keeps_the_scope_that_selected_the_original_database() {
    let source = include_str!("component_package_install.rs");
    let body = source
        .split("pub(crate) fn bind_runtime_workspace(")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn retire_interrupted_runtime_pins(")
        .next()
        .unwrap();
    assert!(body.contains("scope: &AuthenticatedInterconnectScope"));
    assert!(body.contains("require_current(identity, scope)?"));
    assert!(body.contains("initialize_workspace(identity, writer, store, scope)?"));
    assert!(!body.contains("current_scope(identity)"));
}

#[test]
fn desktop_installs_hosts_before_main_window_and_uses_original_warmup_and_logout() {
    let source = include_str!("main.rs");
    let setup = source.split(".setup(move |app| {").nth(1).unwrap();
    assert!(
        setup
            .find("component_local_runtime::install(app.handle(), &local_component_data_root)?")
            .unwrap()
            < setup.find("WebviewWindowBuilder::from_config").unwrap()
    );
    assert!(source.contains(
        "component_local_runtime::bind_instance_retirement(app.handle(), &component_event_app)"
    ));
    let warmup = source
        .split("fn warm_authenticated_postgres(")
        .nth(1)
        .unwrap()
        .split("fn warm_authenticated_postgres_in_order(")
        .next()
        .unwrap();
    assert!(warmup.contains("ensure_authenticated_resource_store(&app, &person_id)"));
    assert!(warmup.contains("component_local_runtime::bind_authenticated_workspace(&app, &scope)"));
    assert!(
        source
            .find("component_local_runtime::retire_person(app, person_id)")
            .unwrap()
            < source
                .find("resource_use.clear_person_and_components(app, person_id)")
                .unwrap()
    );
    for command in [
        "surface_open",
        "surface_layout",
        "surface_hide",
        "surface_focus",
        "realm_reply",
        "realm_notify",
    ] {
        assert_eq!(
            source
                .matches(&format!(
                    "component_local_realm::component_local_{command},"
                ))
                .count(),
            1
        );
    }
}
