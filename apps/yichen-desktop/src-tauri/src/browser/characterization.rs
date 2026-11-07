use super::*;

use crate::ipc::fresh_trace;
use yichen_contracts::{BrowserNavigationState, CommandOutcome};

fn context(person_id: &str) -> BrowserContext {
    BrowserContext {
        person_id: person_id.to_owned(),
        device_id: "device-01".to_owned(),
        profile_directory: PathBuf::from(format!("person/{person_id}/browser-profile")),
    }
}

fn command<T>(command_id: &str, command_name: &str, payload: T) -> CommandEnvelope<T> {
    let request = CommandEnvelope::new(
        fresh_trace().expect("fresh trace"),
        command_id,
        command_name,
        payload,
    )
    .expect("valid browser command");
    assert_eq!(request.command, command_name);
    request.validate().expect("valid browser command envelope");
    request
}

fn response_data<T>(response: CommandResponseEnvelope<T>, command_id: &str) -> T {
    response
        .validate()
        .expect("valid browser response envelope");
    assert_eq!(response.command_id, command_id);
    match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => panic!("browser command failed: {error:?}"),
    }
}

#[test]
fn desktop_browser_command_flow_preserves_state_contracts() {
    let state = DesktopBrowserState::default();
    let owner = context("person-a");

    let create_id = "browser-characterization-create";
    let created = response_data(
        state
            .handle_create(
                command(
                    create_id,
                    BROWSER_CREATE_COMMAND,
                    BrowserCreateRequest { initial_url: None },
                ),
                Some(owner.clone()),
                true,
            )
            .expect("create response"),
        create_id,
    );
    created.validate().expect("valid create snapshot");
    assert_eq!(created.schema_version, BROWSER_MODULE_SCHEMA_VERSION);
    assert_eq!(created.scope, BrowserRuntimeScope::LocalPersonal);
    assert!(created.blocked_popups.is_empty());
    assert_eq!(created.instances.len(), 1);
    let browser_instance_id = created.instances[0].browser_instance_id.clone();
    assert_eq!(browser_instance_id, "browser-0000000000000001");
    assert_eq!(created.instances[0].current_url, None);
    assert_eq!(
        created.instances[0].navigation_state,
        BrowserNavigationState::Empty
    );

    let navigate_id = "browser-characterization-navigate";
    let destination = "https://example.com/characterization";
    let navigated = response_data(
        state
            .handle_navigate(
                command(
                    navigate_id,
                    BROWSER_NAVIGATE_COMMAND,
                    BrowserNavigateRequest {
                        browser_instance_id: browser_instance_id.clone(),
                        url: destination.to_owned(),
                    },
                ),
                Some(owner.clone()),
                true,
            )
            .expect("navigate response"),
        navigate_id,
    );
    navigated.validate().expect("valid navigate snapshot");
    assert_eq!(navigated.instances.len(), 1);
    assert_eq!(
        navigated.instances[0].browser_instance_id,
        browser_instance_id
    );
    assert_eq!(
        navigated.instances[0].current_url.as_deref(),
        Some(destination)
    );
    assert_eq!(
        navigated.instances[0].navigation_state,
        BrowserNavigationState::Ready
    );

    let refresh_id = "browser-characterization-refresh";
    let refreshed = response_data(
        state
            .handle_refresh(
                command(
                    refresh_id,
                    BROWSER_REFRESH_COMMAND,
                    BrowserRefreshRequest {
                        browser_instance_id: browser_instance_id.clone(),
                    },
                ),
                Some(owner.clone()),
                true,
            )
            .expect("refresh response"),
        refresh_id,
    );
    refreshed.validate().expect("valid refresh snapshot");
    assert_eq!(refreshed.instances.len(), 1);
    assert_eq!(
        refreshed.instances[0].browser_instance_id,
        browser_instance_id
    );
    assert_eq!(
        refreshed.instances[0].current_url.as_deref(),
        Some(destination)
    );
    assert_eq!(
        refreshed.instances[0].navigation_state,
        BrowserNavigationState::Ready
    );

    let close_id = "browser-characterization-close";
    let closed = response_data(
        state
            .handle_close(
                command(
                    close_id,
                    BROWSER_CLOSE_COMMAND,
                    BrowserCloseRequest {
                        browser_instance_id: browser_instance_id.clone(),
                    },
                ),
                Some(owner.clone()),
                true,
            )
            .expect("close response"),
        close_id,
    );
    closed.validate().expect("valid close snapshot");
    assert!(closed.instances.is_empty());
    assert!(closed.blocked_popups.is_empty());

    let snapshot_id = "browser-characterization-snapshot";
    let snapshot = response_data(
        state
            .handle_snapshot(
                command(
                    snapshot_id,
                    BROWSER_SNAPSHOT_COMMAND,
                    BrowserSnapshotRequest {},
                ),
                Some(owner.clone()),
                true,
            )
            .expect("snapshot response"),
        snapshot_id,
    );
    snapshot.validate().expect("valid final snapshot");
    assert!(snapshot.instances.is_empty());
    assert!(snapshot.blocked_popups.is_empty());

    let close_again_id = "browser-characterization-close-again";
    let closed_again = response_data(
        state
            .handle_close(
                command(
                    close_again_id,
                    BROWSER_CLOSE_COMMAND,
                    BrowserCloseRequest {
                        browser_instance_id,
                    },
                ),
                Some(owner),
                true,
            )
            .expect("idempotent close response"),
        close_again_id,
    );
    assert!(closed_again.instances.is_empty());
    assert!(closed_again.blocked_popups.is_empty());
}
