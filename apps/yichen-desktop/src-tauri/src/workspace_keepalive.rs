use super::*;

pub(super) use yichen_interconnect::client::KEEPALIVE_OPERATION as OPERATION;
use yichen_interconnect::client::KEEPALIVE_INTERVAL as INTERVAL;
#[path = "workspace_keepalive/file_window_close.rs"]
mod file_window_close;
pub(super) use file_window_close::{FileWindowCloseDispatcher, flush_pending_closes, invoke_file_window_open};
pub(crate) use file_window_close::workspace_local_files_window_close;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepaliveAck {
    workspace_id: String,
    member_id: String,
    device_id: String,
    observed_at_unix_ms: u64,
}

pub(super) fn respond(
    request: &RemoteRequestEnvelope<Value>,
    context: &ServerHostContext,
    established: &yichen_contracts::ServerSessionEstablished,
    profile: ServerContentProfile,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    validate_payload(request)?;
    let granted = ["workspace.read", "workspace.page.read"]
        .into_iter()
        .try_fold(false, |granted, capability| {
            context
                .session_store
                .session_has_capability(&established.session_id, capability, now)
                .map(|available| granted || available)
        })
        .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?;
    if !granted
        || !context
            .capability_limiter
            .allow(established, request.effect, now)?
    {
        return Err("remote.capability_forbidden");
    }
    // An acknowledgement means the authenticated device timestamp was committed,
    // not merely that a best-effort monitoring write was attempted.
    context
        .session_store
        .record_current_successful_interaction(&established.session_id, now)
        .map_err(|error| map_session_error_or(error, "remote.keepalive_unavailable"))?;
    if !profile.is_mobile() && file_projection::installed_metadata(context, established, now)?
        && let Some(source) = &context.file_source {
        source.observe_display_activity(established, now)?;
    }
    let data = serde_json::to_value(KeepaliveAck {
        workspace_id: established.workspace_id.clone(),
        member_id: established.member_id.clone(),
        device_id: established.device_id.clone(),
        observed_at_unix_ms: now,
    })
    .map_err(|_| "remote.response_invalid")?;
    Ok(RemoteWireResponse::Session {
        response: Box::new(successful_remote_response(request, data, now)),
    })
}

fn validate_payload(request: &RemoteRequestEnvelope<Value>) -> Result<(), &'static str> {
    if request.effect != RemoteRequestEffect::ReadOnly
        || request.idempotency.is_some()
        || !request
            .payload
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
    {
        return Err("remote.invalid_request");
    }
    Ok(())
}

pub(super) fn start(app: AppHandle, stopped: Arc<AtomicBool>) -> Result<JoinHandle<()>, &'static str> {
    thread::Builder::new()
        .name("workspace-keepalive".to_owned())
        .spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                refresh_connected_workspaces(&app, &stopped);
                let deadline = std::time::Instant::now() + INTERVAL;
                while !stopped.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    if app.state::<DesktopInterconnectState>().file_window_closes.take_request() { break; }
                    thread::park_timeout(Duration::from_secs(1));
                }
            }
        })
        .map_err(|_| "interconnect.keepalive_unavailable")
}

fn refresh_connected_workspaces(app: &AppHandle, stopped: &AtomicBool) {
    // Reclaim display-only resources even after logout or loss of a short
    // session. No worker/DB is constructed and no directory is enumerated.
    if let Ok(now) = ipc::unix_time_ms()
        && let Some(files) = app.try_state::<crate::local_file_runtime::DesktopLocalFilesState>() {
        let _ = files.expire_file_windows(now);
    }
    let identity = app.state::<DesktopIdentityState>();
    let runtime = app.state::<DesktopInterconnectState>();
    let scope = match identity.authenticated_interconnect_scope() {
        Ok(scope) => scope,
        Err(_) => return,
    };
    if let Some(files) = app.try_state::<crate::local_file_runtime::DesktopLocalFilesState>() {
        let _ = files.release_detached_owner_file_windows(scope.as_ref());
    }
    let Some(scope) = scope else { return; };
    if !stopped.load(Ordering::Acquire) {
        super::file_transfer_client::schedule(app);
    }
    let known = WorkspaceConnectionStore::load(&scope.profile);
    if let (Ok(known), Ok(personal_intents)) = (&known, runtime.connected_personal_workspaces(&scope)) {
        let personal: Vec<_> = known.iter()
            .filter(|connection| personal_keepalive_target(connection, &personal_intents)).collect();
        for batch in personal.chunks(4) {
            if stopped.load(Ordering::Acquire) { break; }
            thread::scope(|workers| {
                for connection in batch {
                    let scope = &scope;
                    workers.spawn(move || {
                        if !stopped.load(Ordering::Acquire)
                            && let Err(code) = pdi_client::renew_online_if_due(app, scope, &connection.workspace_id) {
                            crate::interconnect_debug::record("workspace.personal_keepalive", Some(code), 0, None, None);
                        }
                    });
                }
            });
        }
    }
    if let Ok(now) = ipc::unix_time_ms() {
        let _ = refresh_local_owner(&identity, &app.state::<DesktopPostgresState>(), now);
        if let Err(code) = crate::server_appearance_placement::maintain(app, &scope, now) {
            crate::interconnect_debug::record("server.appearance_placement", Some(code), 0, None, None);
        }
    }
    let Ok(known) = known else { return; };
    let Ok(intents) = runtime.client_sessions.connected_workspaces(&scope.native.owner_person_id,
        &scope.native.device_id) else {
        return;
    };
    let connected: Vec<_> = known
        .into_iter()
        .filter(|connection| {
            connection.kind == WorkspaceEntryKind::Server
                && intents.contains(&connection.workspace_id)
        })
        .collect();
    // A slow/unreachable peer must not serialize all otherwise healthy peers.
    for batch in connected.chunks(4) {
        if stopped.load(Ordering::Acquire) {
            break;
        }
        thread::scope(|workers| {
            for connection in batch {
                let identity = &*identity;
                let runtime = &*runtime;
                let scope = &scope;
                workers.spawn(move || {
                    if !stopped.load(Ordering::Acquire) {
                        if refresh_remote(identity, runtime, connection, scope).is_ok() {
                            if let Ok(known) = WorkspaceConnectionStore::load(&scope.profile)
                                && let Some(current) = known.iter().find(|known| known.workspace_id == connection.workspace_id) {
                                let _ = flush_pending_closes(identity, runtime, current, scope);
                            }
                            super::appearance_transport::schedule(app, &connection.workspace_id);
                        }
                    }
                });
            }
        });
    }
}

fn personal_keepalive_target(connection: &KnownWorkspaceConnection, intents: &[String]) -> bool {
    connection.kind == WorkspaceEntryKind::TrustedDevice && connection.personal_link_id.is_none()
        && intents.contains(&connection.workspace_id)
}

fn refresh_local_owner(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    now: u64,
) -> Result<(), &'static str> {
    let license = postgres.primary_server_public_license()?;
    let client = postgres.connect_primary_server_database_with_license(identity, &license)?;
    let (session, client) =
        postgres.establish_cached_local_owner_session(identity, client, &license, now)?;
    PostgresSessionStore::new(client)
        .record_current_successful_interaction(&session.session_id, now)
        .map_err(|error| map_session_error_or(error, "remote.keepalive_unavailable"))
}

fn refresh_remote(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(), &'static str> {
    identity.check_interconnect_scope(scope)?;
    if WorkspaceConnectionStore::load(&scope.profile)?
        .iter()
        .find(|current| current.workspace_id == known.workspace_id)
        != Some(known)
    {
        return Err("remote.request_context_changed");
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let pinned = yichen_interconnect::verify_known_server_license(&server_license)
        .map_err(|_| "server.invitation_invalid")?;
    let mut current = known.clone();
    for attempt in 0..2 {
        let cached = || {
            runtime.cached_remote_session(
                &current.workspace_id,
                &scope.native.owner_person_id,
                &scope.native.device_id,
                &server_license.claims.tls_certificate_sha256,
                ipc::unix_time_ms()?,
            )
        };
        let mut session =
            cached()?.filter(|session| cached_server_session_matches(&current, session));
        if session.is_none() {
            let gate = runtime.remote_authentication_gate(
                &current.workspace_id,
                &scope.native.owner_person_id,
                &scope.native.device_id,
            )?;
            let _authentication = gate
                .lock()
                .map_err(|_| "remote.session_cache_unavailable")?;
            session = cached()?.filter(|session| cached_server_session_matches(&current, session));
            if session.is_none() {
                let update = authenticate_known_workspace_scoped_with_locator(
                    identity, runtime, &current, scope, None,
                )?;
                identity.check_interconnect_scope(scope)?;
                commit_authenticated_connection(
                    identity, runtime, scope, Some(&current),
                    update.updated_connection.clone(), update.selected_locator.as_ref(),
                )?;
                current = update.updated_connection;
                session = runtime
                    .cached_remote_session(
                        &current.workspace_id,
                        &scope.native.owner_person_id,
                        &scope.native.device_id,
                        &server_license.claims.tls_certificate_sha256,
                        ipc::unix_time_ms()?,
                    )?
                    .filter(|session| cached_server_session_matches(&current, session));
            }
        }
        let session = session.ok_or("remote.session_expired")?;
        let result = send_keepalive(identity, runtime, scope, &pinned, &server_license, &session);
        identity.check_interconnect_scope(scope)?;
        match result {
            Ok(()) => return runtime.mark_remote_session_success(&session, ipc::unix_time_ms()?),
            Err(error) if remote_session_requires_authentication(error) && attempt == 0 => {
                runtime.invalidate_remote_session_if_current(&session)?;
            }
            Err(error) => return Err(error),
        }
    }
    Err("remote.session_expired")
}

fn send_keepalive(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    pinned: &PinnedServerCertificate,
    license: &ServerLicense,
    session: &RemoteAuthenticatedSession,
) -> Result<(), &'static str> {
    let request = yichen_interconnect::client::keepalive_request(session, ipc::unix_time_ms()?)?;
    let mut connection = control_pool_adapter::checkout(
        identity,
        runtime,
        scope,
        pinned,
        license,
        session,
        yichen_interconnect::ControlLane::Control,
    )?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::Session {
            request: Box::new(request.clone()),
        },
    );
    let result = yichen_interconnect::client::keepalive_result(&request, response?, session)
        .map_err(client_adapter::map_error);
    identity.check_interconnect_scope(scope)?;
    if result.is_ok() {
        connection.finish_success();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> RemoteAuthenticatedSession {
        RemoteAuthenticatedSession {
            schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "1".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("2".repeat(32)),
            workspace_id: "3".repeat(32),
            person_id: "4".repeat(64),
            device_id: "5".repeat(32),
            member_id: Some("6".repeat(32)),
            granted_capabilities: vec!["workspace.read".to_owned()],
            policy_generation: 1,
            created_at_unix_ms: 1_000,
            idle_expires_at_unix_ms: 901_000,
            expires_at_unix_ms: 86_401_000,
        }
    }

    #[test]
    fn connection_intent_survives_authentication_expiry_but_not_explicit_disconnect() {
        let runtime = DesktopInterconnectState::default();
        let session = session();
        let person = session.person_id.clone();
        let device = session.device_id.clone();
        runtime
            .remember_remote_session("cert", session.clone(), 1_000)
            .unwrap();
        assert!(
            runtime
                .cached_remote_session(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "cert",
                    session.expires_at_unix_ms,
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(runtime.client_sessions.connected_workspaces(&person, &device).unwrap(),
            vec![session.workspace_id.clone()]);
        runtime
            .invalidate_remote_session(&session.workspace_id)
            .unwrap();
        assert!(runtime.client_sessions.connected_workspaces(&person, &device).unwrap().is_empty());
        runtime
            .remember_remote_session("cert", session, 1_000)
            .unwrap();
        runtime.clear_remote_sessions().unwrap();
        assert!(runtime.client_sessions.connected_workspaces(&person, &device).unwrap().is_empty());
    }

    #[test]
    fn personal_online_keepalive_selects_only_explicit_nonretired_personal_intents() {
        let mut connection = KnownWorkspaceConnection {
            workspace_id: "7".repeat(32), display_name: "Synthetic Personal".into(),
            kind: WorkspaceEntryKind::TrustedDevice, invitation_code: String::new(),
            server_id: None, device_id: Some("8".repeat(32)), application_id: None,
            member_card: None, personal_workspace_descriptor: None, personal_link_id: None,
            local_alias: None, cached_role: None, cached_role_id: None,
            cached_role_display_name: None, public_description: None,
            cached_role_at_unix_ms: None, last_diagnostic: None,
        };
        let intents = vec![connection.workspace_id.clone()];
        assert!(!personal_keepalive_target(&connection, &[]));
        assert!(personal_keepalive_target(&connection, &intents));
        connection.personal_link_id = Some("retired-link".into());
        assert!(!personal_keepalive_target(&connection, &intents));
        connection.personal_link_id = None;
        connection.kind = WorkspaceEntryKind::Server;
        assert!(!personal_keepalive_target(&connection, &intents));
        connection.kind = WorkspaceEntryKind::LocalPersonal;
        assert!(!personal_keepalive_target(&connection, &intents));
    }

    #[test]
    fn keepalive_never_accepts_claimed_member_device_or_client_timestamps() {
        let mut request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root("1".repeat(32), "2".repeat(16)).expect("trace"),
            request_id: "3".repeat(32),
            workspace_id: "4".repeat(32),
            scope: RemoteRequestScope::Session {
                session_id: "5".repeat(32),
            },
            operation: OPERATION.to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            client_time_unix_ms: 1_000,
            payload: serde_json::json!({}),
            idempotency: None,
        };
        assert!(validate_payload(&request).is_ok());
        for payload in [
            serde_json::json!({"member_id":"other"}),
            serde_json::json!({"device_id":"other"}),
            serde_json::json!({"observed_at_unix_ms":900000000}),
            serde_json::json!({"owner":true}),
            serde_json::json!([]),
            serde_json::Value::Null,
        ] {
            request.payload = payload;
            assert_eq!(validate_payload(&request), Err("remote.invalid_request"));
        }
        request.payload = serde_json::json!({});
        request.effect = RemoteRequestEffect::Mutation;
        assert_eq!(validate_payload(&request), Err("remote.invalid_request"));
    }

    #[test]
    fn keepalive_ack_is_bound_to_the_authenticated_workspace_member_and_device() {
        let session = session();
        let mut ack = KeepaliveAck {
            workspace_id: session.workspace_id.clone(),
            member_id: session.member_id.clone().expect("member"),
            device_id: session.device_id.clone(),
            observed_at_unix_ms: 2_000,
        };
        assert!(validate_ack(&ack, &session).is_ok());
        ack.member_id = "7".repeat(32);
        assert_eq!(
            validate_ack(&ack, &session),
            Err("remote.response_binding_invalid")
        );
        ack.member_id = session.member_id.clone().expect("member");
        ack.device_id = "8".repeat(32);
        assert_eq!(
            validate_ack(&ack, &session),
            Err("remote.response_binding_invalid")
        );
        ack.device_id = session.device_id.clone();
        ack.workspace_id = "9".repeat(32);
        assert_eq!(
            validate_ack(&ack, &session),
            Err("remote.response_binding_invalid")
        );
        ack.workspace_id = session.workspace_id.clone();
        ack.observed_at_unix_ms = 0;
        assert_eq!(
            validate_ack(&ack, &session),
            Err("remote.response_binding_invalid")
        );
    }

    fn validate_ack(ack: &KeepaliveAck, session: &RemoteAuthenticatedSession) -> Result<(), &'static str> {
        let request = yichen_interconnect::client::keepalive_request(session, 2_000)?;
        let response = RemoteWireResponse::Session { response: Box::new(successful_remote_response(
            &request, serde_json::to_value(ack).map_err(|_| "remote.response_invalid")?, 2_000)) };
        yichen_interconnect::client::keepalive_result(&request, response, session)
            .map_err(client_adapter::map_error)
    }
}
