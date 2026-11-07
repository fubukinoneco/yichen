use super::*;
use crate::browser_service::network::BrowserNavigationGrant;

fn context() -> BrowserContext {
    BrowserContext { person_id: "b7-person".into(), device_id: "b7-device".into(), profile_directory: PathBuf::from("synthetic/b7-profile") }
}

fn command<T>(name: &str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(crate::ipc::fresh_trace().unwrap(), "b7-command", name, payload).unwrap()
}

fn grant() -> Arc<Mutex<BrowserNavigationGrant>> {
    Arc::new(Mutex::new(BrowserNavigationGrant::for_resolved_destination(
        "https://example.com/", &["93.184.216.34".parse().unwrap()],
    ).unwrap()))
}

fn register(state: &DesktopBrowserState, id: &str) -> Result<(), &'static str> {
    state.with_scope(context(), |runtime| runtime.register_controlled(id, "https://example.com/", grant(), 1))?
}

#[test]
fn controlled_three_and_personal_128_are_independent() {
    let state = DesktopBrowserState::default();
    for index in 1..=3 {
        register(&state, &format!("beichen-browser-{index:016x}")).unwrap();
    }
    assert_eq!(register(&state, "beichen-browser-0000000000000004"), Err("browser.controlled_instance_limit_reached"));
    for _ in 0..128 {
        state.handle_create(command(BROWSER_CREATE_COMMAND, BrowserCreateRequest { initial_url: None }), Some(context()), true).unwrap();
    }
    assert_eq!(state.handle_create(command(BROWSER_CREATE_COMMAND, BrowserCreateRequest { initial_url: None }), Some(context()), true).unwrap_err(), "browser.instance_limit_reached");
    let runtime = state.inner.lock().unwrap();
    assert_eq!(runtime.personal_instance_count(), 128);
    assert_eq!(runtime.instances.len(), 131);
    assert!(runtime.snapshot().validate().is_ok());
}

#[test]
fn controlled_detach_keeps_page_metadata_grant_and_running_intent() {
    let state = DesktopBrowserState::default();
    let id = "beichen-browser-0000000000000001";
    register(&state, id).unwrap();
    let mut runtime = state.inner.lock().unwrap();
    runtime.surface_sessions.insert(id.into(), "b7-view".into());
    assert!(runtime.detach_controlled_view(id));
    assert!(!runtime.surface_sessions.contains_key(id));
    assert!(runtime.instances[id].is_beichen_controlled());
    assert_eq!(runtime.instances[id].execution_state, BrowserExecutionState::Running);
    assert!(runtime.execution_controls[id].desired_running);
    assert!(runtime.controlled_navigation_grants.contains_key(id));
    assert!(!runtime.detach_controlled_view("browser-ordinary"));
}

#[test]
fn expired_restore_cannot_recreate_same_url_as_a_different_session() {
    let state = DesktopBrowserState::default();
    let id = "beichen-browser-0000000000000001";
    let restore = || command(BROWSER_RESTORE_COMMAND, BrowserRestoreRequest {
        browser_instance_id: id.into(), initial_url: Some("https://example.com/".into()),
    });
    assert_eq!(state.handle_restore(restore(), Some(context()), true).unwrap_err(), "browser.controlled_instance_expired");
    register(&state, id).unwrap();
    state.handle_restore(restore(), Some(context()), true).unwrap();
    assert_eq!(state.inner.lock().unwrap().instances.len(), 1);
}

#[test]
fn ordinary_close_cannot_delete_service_binding_or_release_a_controlled_slot() {
    let state = DesktopBrowserState::default();
    let id = "beichen-browser-0000000000000001";
    register(&state, id).unwrap();
    let close = || command(BROWSER_CLOSE_COMMAND, BrowserCloseRequest { browser_instance_id: id.into() });
    assert_eq!(state.validate_close_request(&close(), Some(context()), true), Err("browser.controlled_instance_requires_service_close"));
    assert_eq!(state.handle_close(close(), Some(context()), true).unwrap_err(), "browser.controlled_instance_requires_service_close");
    assert!(state.inner.lock().unwrap().instances.contains_key(id));
}

#[test]
fn local_navigation_uses_the_same_exact_origin_grant() {
    let state = DesktopBrowserState::default();
    let id = "beichen-browser-0000000000000001";
    register(&state, id).unwrap();
    assert!(state.require_controlled_destination(id, "https://example.com/input").is_ok());
    assert_eq!(state.require_controlled_destination(id, "https://other.example/input"), Err("browser.controlled_navigation_denied"));
}
